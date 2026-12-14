#!/usr/bin/env -S python3 -I -B
"""Publish reusable Workspace and teaching content via the stage's public portal only."""
import argparse
from datetime import datetime, timedelta, timezone
from functools import partial
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import ssl
import stat
import sys
from urllib.parse import urlencode
from uuid import UUID

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
from cluster_site import ROOT, STAGES, Site, load_config
from cluster_service_configs import PROJECT_DEFAULTS, PYTORCH, _routing_sample, pytorch_p40


class SeedError(Exception):
    """Only messages safe to print. Never include response bodies or credentials."""


def portal(site, stage, base_url):
    expected = site.portal_url(stage)
    if base_url != expected or sum(site.portal_url(s) == expected for s in STAGES) != 1:
        raise SeedError(f'LABWEAVER_BASE_URL must exactly match the unique {stage} portal in LABWEAVER_BOOTSTRAP_VARS')
    return expected


def read_pat(path):
    if not path.is_absolute() or path.resolve().is_relative_to(ROOT):
        raise SeedError('LABWEAVER_SEED_TOKEN_FILE must be an absolute path outside the repository')
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), 'rb') as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise SeedError('Use an owner-only regular file (0600) for LABWEAVER_SEED_TOKEN_FILE')
        token = stream.read().removesuffix(b'\n').removesuffix(b'\r')
    if not re.fullmatch(rb'lwpat_[A-Za-z0-9_-]+', token):
        raise SeedError('Expected one personal access token from the portal’s Account → Tokens page')
    return token.decode('ascii')


def identifier(row, key='id'):
    return str(UUID(row[key]))


class Portal:
    def __init__(self, site, stage, check):
        self.base = portal(site, stage, os.environ.get('LABWEAVER_BASE_URL'))
        self.stage = stage
        self.check = check
        self.registry = site.registry
        self.token = read_pat(Path(os.environ.get('LABWEAVER_SEED_TOKEN_FILE', '')))
        # Direct HTTPS, no proxy discovery, redirects, password grants or cookie jar.
        self.connection = http.client.HTTPSConnection(site.portal(stage), timeout=30,
                                                       context=ssl.create_default_context())
        me = self.request('me')
        if me['issuer'] != site.issuer(stage) or not me['subject'] or 'platform_admin' not in me['roles']:
            raise SeedError('A platform administrator token issued for this stage is required')
        if me['consent']['accountStatus'] != 'active' or not me['consent']['accepted']:
            raise SeedError('Sign in to the portal with an active account and accept the current policies first')
        self.owner = hashlib.sha256(f"{me['issuer']}\n{me['subject']}".encode()).hexdigest()[:20]

    def request(self, path, *, query=None, body=None, label=None):
        target = '/api/v1/' + path
        headers = {'Authorization': 'Bearer ' + self.token, 'Accept': 'application/json'}
        data = None
        if body is not None:
            if self.check:
                raise SeedError(f'未安装或未完成：{label}（--check 不写入）')
            key = hashlib.sha256(f'{path}\n{label}'.encode()).hexdigest()
            headers.update({'Content-Type': 'application/json',
                            'Idempotency-Key': f'lw-seed-v1-{self.stage}-{key}'})
            data = json.dumps(body, ensure_ascii=False).encode()
        if query:
            target += '?' + urlencode(query)
        method = 'POST' if data is not None else 'GET'
        self.connection.request(method, target, data, headers)
        response = self.connection.getresponse()
        raw = response.read()
        if response.status not in (200, 201):
            try:
                problem = json.loads(raw)
            except ValueError:
                problem = None
            code = problem.get('diagnosticCode') if isinstance(problem, dict) else None
            safe = isinstance(code, str) and re.fullmatch('[a-z_]{2,64}', code) and not code.startswith('lwpat_')
            detail = f' ({code})' if safe else ''
            # The path may contain deployment approval and verification identifiers.
            route = re.sub(r'/[0-9a-f-]{36}(?=/|$)', '/{id}', path)
            raise SeedError(f'{method} /api/v1/{route}: HTTP {response.status}{detail}')
        return json.loads(raw)

    def pages(self, path, *, limit=200, **query):
        # Resource ImageList accepts neither limit nor offset on its initial request.
        if limit:
            query['limit'] = limit
        seen = set()
        while True:
            page = self.request(path, query=query)
            yield from page['items']
            cursor = page.get('nextCursor')
            if not cursor:
                return
            if cursor in seen:
                raise SeedError(f'{path}: repeated pagination cursor')
            seen.add(cursor)
            query['cursor'] = cursor

    def ensure(self, path, label, body, existing, *, release_for=None):
        if existing is None:
            row = self.request(path, body=body, label=label)
        else:
            row = existing
        if release_for is not None:
            check_content(row, {'experimentId': release_for, 'version': 1}, label)
            check_content(row['snapshot'], body, label)
        else:
            check_content(row, body, label)
        print(f'{"已复用" if existing else "已发布"}：{label}  {identifier(row)}')
        return row


def check_content(actual, desired, label):
    if any(key not in actual or actual[key] != value for key, value in desired.items()):
        raise SeedError(f'{label}：同名内容或版本不一致，未覆盖；请人工检查。')


def unique(rows, label):
    found = None
    for row in rows:
        if found is not None:
            raise SeedError(f'{label}：存在多个候选项，拒绝自动选择。')
        found = row
    return found


def builtin(images, name, registry, *, required=True):
    image = unique((i for i in images if i['kind'] == 'container' and i['status'] == 'ready'
                    and i['projectId'] is None and i['source'].get('builtin', {}).get('name') == name), name)
    if image is None:
        if required:
            raise SeedError(f'缺少已就绪的平台内置镜像 {name}，请先检查当前阶段部署及镜像自检。')
        return None
    prefix = f'{registry}/labweaver/{name}@sha256:'
    if not re.fullmatch(re.escape(prefix) + '[0-9a-f]{64}', image['digest'] or ''):
        raise SeedError(f'{name}：镜像不是本站 Harbor 的完整 digest 引用。')
    return image


def vm_disk(images, selected):
    disks = [i for i in images if i['kind'] == 'vm_disk' and i['status'] == 'ready'
             and i['projectId'] is None and i['source'].get('upload', {}).get('format') in ('qcow2', 'raw')]
    if selected is not None:
        disk = unique((i for i in disks if identifier(i, 'imageId') == str(selected)), 'VM')
        if disk is None:
            raise SeedError('--vm-image 必须是本阶段已就绪的公共 VM 磁盘（不支持 LXC 或项目私有镜像）。')
        return disk
    # Display names do not establish the OS, firmware or virtiofs support.
    lock = yaml.safe_load((ROOT / 'deploy/versions.lock.yml').read_text())
    hashes = {base['disk_sha256'] for base in lock['platform_vm_bases'] if base['release'] == 'ubuntu-24.04'}
    return unique((i for i in disks if i['source']['upload']['sha256'] in hashes), 'Ubuntu 24.04 VM（请指定 --vm-image）')


def resource(name, kind, spec, depends=()):
    return {'name': name, 'kind': kind, 'spec': spec, 'dependsOn': list(depends),
            'guestSupportsVirtiofs': kind == 'vm', 'deletePolicy': 'delete'}


def container(name, image, *, online=False, docker=False, desktop=False, gpu=None, group=None, depends=()):
    profile = {'name': image['source']['builtin']['name'], 'imageId': identifier(image, 'imageId'),
               'cpu': '2' if docker else '1', 'memory': '4Gi' if docker else '2Gi',
               'diskGiB': 20 if docker else 5, 'maxTimeoutSeconds': 3600,
               'sudo': online and (image['capabilities'] or {}).get('sudo') == 'ok',
               'dockerMode': 'rootless' if docker else 'none',
               'egressPolicy': 'public-web' if online else 'offline', 'gpu': gpu, 'nodeGroup': group}
    spec = {'profile': profile}
    if desktop:
        # Resource accounts for the additional 1 GiB; memory remains the base request.
        spec['desktop'] = True
    return resource(name, 'container', spec, depends)


def vm(image, *, group=None, depends=()):
    disk_size = max(20, ((image['sizeBytes'] or 0) + (1 << 30) - 1) >> 30)
    spec = {'imageId': identifier(image, 'imageId'), 'cpu': 2, 'memory': '4Gi',
            'systemDiskGiB': disk_size, 'firmware': 'bios', 'start': True,
            'sshAuthorizedKeys': [], 'egressPolicy': 'offline', 'nodeGroup': group}
    if group:
        spec['gpu'] = {'mode': 'vm_passthrough', 'count': 1}
    return resource('vm', 'vm', spec, depends)


def template(name, *resources, backing='local'):
    parameters = {}
    if all(r['kind'] == 'container' for r in resources):
        for key in ('cpu', 'memory'):
            parameters[key] = {'default': resources[0]['spec']['profile'][key],
                               'fields': [{'resource': r['name'], 'pointer': '/profile/' + key} for r in resources]}
    return {'name': name, 'version': '1', 'visibility': 'platform', 'ownerId': None, 'parameters': parameters,
            'sharedDirectory': {'sizeGiB': 5, 'backing': backing}, 'resources': list(resources)}


# Run on an isolated task volume, not in a student's persistent Workspace.
SUM_TASK = r'''set -eu
cat > sum.c <<'SOURCE'
#include <stdio.h>
int main(void) {
    long long a, b;
    if (scanf("%lld%lld", &a, &b) != 2) return 1;
    printf("%lld\n", a + b);
    return 0;
}
SOURCE
gcc -std=c17 sum.c -o sum-c
g++ -x c++ -std=c++17 sum.c -o sum-cpp
for program in sum-c sum-cpp; do
    value=$(printf '%s\n' '-7 5' | "./$program")
    printf '%s: -7 + 5 = %s\n' "$program" "$value"
    test "$value" = -2
done > sums.txt
cat sums.txt'''


def teaching_template(ubuntu):
    return template('C/C++ · 整数求和实验', container('code', ubuntu))


def xv6_template(image):
    return template('xv6 RISC-V · 用户程序与文件系统（QEMU TCG）', container('xv6', image))


def p40_evidence(grant, images, resource, execution):
    # A project Harbor import is immutable. A builtin ID, in contrast, can point
    # to a newer digest after a rollout and cannot substantiate an old execution.
    if (resource['kind'] != 'container' or resource['status'] not in ('ready', 'stopped')
            or resource['resourceId'] != grant['resourceId'] or execution['resourceId'] != resource['resourceId']
            or execution['executionId'] != grant['executionId'] or execution['state'] != 'succeeded'
            or execution['exitCode'] != 0 or not execution['outputAvailable'] or execution['stdout']['truncated']
            or execution['shell'] is not None or execution['argv'] != ['/usr/local/bin/check-pytorch-p40']):
        return False
    profile = resource['spec']['profile']
    if (profile.get('sudo', False) or profile.get('nodeGroup') != grant['nodeGroup']
            or profile.get('gpu') != {'mode': grant['mode'], 'count': 1}):
        return False
    if not any(i['kind'] == 'container' and i['status'] == 'ready' and i['imageId'] == profile['imageId']
               and i['projectId'] == resource['projectId'] and i['digest'] == grant['imageDigest']
               and i['source'].get('harbor', {}).get('reference') == grant['imageDigest'] for i in images):
        return False
    try:
        return json.loads(execution['stdout']['text']) == grant['check']
    except ValueError:
        return False


def pytorch_template(image, grant, groups):
    if not image or not grant or image['digest'] != grant['imageDigest']:
        return None
    name, mode = grant['nodeGroup'], grant['mode']
    # Resource places by group + GPU mode, not GPU model. A mixed group can
    # therefore land a student on a card that never passed this check.
    devices = [gpu for group in groups if group['name'] == name for gpu in group['gpu']
               if gpu['mode'] == mode and gpu['allocatable'] > 0]
    if not devices or not all(re.search(r'(?<![A-Z0-9])P40(?![A-Z0-9])', d['model'].upper()) for d in devices):
        return None
    dev = container('torch', image, gpu={'mode': mode, 'count': 1}, group=name)
    dev['spec']['profile']['memory'] = '4Gi'
    return template('PyTorch 2.14.1 · CUDA 12.6 · P40', dev)


def builtin_templates(ubuntu, docker, desktop, cuda, disk, groups):
    yield template('Ubuntu 24.04 · 单机开发与数据分析', container('dev', ubuntu, online=True))
    if desktop and (desktop['capabilities'] or {}).get('desktop') is True:
        yield template('Ubuntu 24.04 · 图形桌面', container('desktop', desktop, online=True, desktop=True))
    else:
        print('未发布图形桌面：需要已就绪的 ubuntu-24.04-desktop 内置镜像，且自检 desktop=true。', file=sys.stderr)
    yield teaching_template(ubuntu)
    yield template('C/C++ · 求和示例任务（gVisor）', resource('sum', 'task', {
        'class': 'batch', 'imageId': identifier(ubuntu, 'imageId'), 'argv': ['sh', '-c', SUM_TASK],
        'cpu': '1', 'memory': '1Gi', 'timeoutSeconds': 120, 'egressPolicy': 'offline',
        'outputPaths': ['sums.txt']}))
    yield template('Ubuntu 24.04 · 双容器共享 /workspace', container('builder', ubuntu),
                   container('runner', ubuntu, depends=('builder',)))
    if docker and (docker['capabilities'] or {}).get('docker') == 'ok':
        yield template('Ubuntu 24.04 · Rootless Docker', container('docker', docker, online=True, docker=True))
    devices = sorted((gpu['mode'], group['name'], gpu['model'].upper())
                     for group in groups for gpu in group['gpu'] if gpu['allocatable'] > 0)
    # vector_add is compiled for sm_61 and sm_70 only. This is not a PyTorch image.
    target = next(((mode, group) for mode, group, model in devices
                   if mode in ('time_slice', 'exclusive') and ('P40' in model or 'V100' in model)), None)
    if cuda and target:
        mode, group = target
        yield template('CUDA · GPU 向量加法（运行 vector_add）',
                       container('cuda', cuda, gpu={'mode': mode, 'count': 1}, group=group))
    else:
        print('未发布 CUDA：需要 cuda-check 内置镜像和可分配的 P40/V100 容器 GPU。', file=sys.stderr)
    if not disk:
        print('未发布 VM：未匹配锁定磁盘；可用 --vm-image 指定已验证的 Ubuntu 24.04 BIOS cloud-init + virtiofs 平台磁盘。', file=sys.stderr)
        return
    yield template('Ubuntu 24.04 · 单机 VM', vm(disk))
    yield template('Ubuntu 24.04 · 容器与 VM 共享 /workspace', container('dev', ubuntu), vm(disk, depends=('dev',)))
    yield template('Ubuntu 24.04 · VM 网络共享目录', vm(disk), backing='network')
    passthrough = next((group for mode, group, model in devices if mode == 'vm_passthrough' and 'V100' in model), None)
    if passthrough:
        yield template('Ubuntu 24.04 · V100 直通 VM（需 GPU 配额）', vm(disk, group=passthrough))


def installed_templates(rows, desired):
    # listTemplates returns every visible version, including private families with the same name.
    families = {body['name']: [] for body in desired}
    for row in rows:
        if row['name'] in families and row['visibility'] == 'platform' and row['ownerId'] is None:
            families[row['name']].append(row)
    found = {}
    for body in desired:
        name = body['name']
        family = families[name]
        if family:
            previous = unique((t for t in family if t['version'] == body['version']), name)
            if previous is None:
                raise SeedError(f'{name}：已有同名平台模板族但版本不匹配，未修改。')
            check_content(previous, body, name)
            found[name] = previous
    return found


def publish_templates(api, desired):
    installed = installed_templates(api.pages('templates'), desired)
    return {t['name']: api.ensure('templates', t['name'], t, installed.get(t['name'])) for t in desired}


def exercise_title(language):
    if language == 'xv6':
        return 'xv6 RISC-V：第一个用户程序'
    return f'{language} 入门：两整数求和'


def sum_instructions(source, compiler):
    return f'''从标准输入读入两个整数（空格分隔），输出它们的和，单独一行，不要输出提示语。使用 long long 处理负数及大整数。

1. 开始实验，打开 code 容器，在 /workspace 下保存 {source}。
2. 在终端运行：

    cd /workspace
    {compiler} -Wall {source} -o sum
    printf '%s\\n' '-7 5' | ./sum

应输出 -2。再试 0 0 和 2 3，预期分别是 0 和 5。
3. 只提交相对路径 {source}，不要提交编译产物。评测会重新编译并运行，超时或错误输出会影响得分。成绩由教师发布后可见。'''


XV6_INSTRUCTIONS = '''在 MIT xv6 的 RISC-V 用户态编写一个程序，使用 xv6 的 printf 或 write 输出一行 xv6-student: hello，然后调用 exit(0)。

1. 打开 xv6 容器终端，执行 cd /workspace && xv6-start。已有 student.c 不会被覆盖。
2. 编辑 /workspace/student.c。头文件和内核源码可在 /opt/xv6-lab/xv6 下查阅。不要使用宿主机的 libc。
3. 执行 xv6-test。它交叉编译内核与学生程序，生成文件系统，在 QEMU TCG 中启动 xv6 并运行 student。不需要 KVM 或特权。
4. 只提交相对路径 student.c。评测会在全新环境重建，分别测试首次启动和文件写入、读回后的程序输出，每组 50 分。成绩由教师发布后可见。'''


def exercise(language, template_id, grader_image, created_at):
    # Persisted experiment time, not the controller clock: partial retries produce identical requests.
    opened = datetime.fromisoformat(created_at.replace('Z', '+00:00'))
    due = opened + timedelta(days=365)
    if language == 'xv6':
        instructions = XV6_INSTRUCTIONS
        source, kind = 'student.c', 'script_tests'
        argv = ['python3', '/opt/lw-xv6-grader.py']
        cpu, memory, seconds = '2', '2Gi', 180
    else:
        source, compiler = {'C++': ('main.cpp', 'g++ -std=c++17'), 'C': ('main.c', 'gcc -std=c17')}[language]
        instructions = sum_instructions(source, compiler)
        kind = 'io_cases'
        argv = ['python3', '/opt/lw-grader.py', source]
        cpu, memory, seconds = '1', '1Gi', 60
    return {'title': exercise_title(language), 'instructions': instructions, 'materials': [],
            'templateVersionId': template_id, 'assignmentMode': 'individual', 'opensAt': created_at,
            'dueAt': due.isoformat(timespec='milliseconds').replace('+00:00', 'Z'), 'lateUntil': None,
            'piEnabled': False, 'piModelSettings': None, 'rubric': [], 'gradeVisibility': 'after_release',
            'evalLimit': 10, 'graderTemplate': kind,
            'grader': {'image': grader_image, 'argv': argv,
                       'resources': {'cpu': cpu, 'memory': memory, 'gpu': None}, 'timeoutSeconds': seconds,
                       'inputPaths': [source], 'resultPath': 'result.json'}}


def check_project(project, body):
    check_content(project, {**body, 'hidden': False, 'organizationId': None,
                            'billingProjectId': identifier(project)}, '教学样例付款项目')


def routing_template(images, sha256, ubuntu):
    from cluster_network_sample import network_template

    disk = unique((i for i in images if i['kind'] == 'vm_disk' and i['projectId'] is None
                   and i['status'] == 'ready' and i['source'].get('upload', {}).get('sha256') == sha256),
                  '路由教学专用磁盘')
    body = network_template(disk, verified_vm_image=sha256, report_image=ubuntu)
    if not body:
        raise SeedError('三节点模板需要独立核准的限权教学磁盘，普通 VM 不能替代。')
    return body


def quantity(value, *, memory=False):
    # Same integer quantities as Resource: bytes (including binary units) or millicores.
    match = re.fullmatch(r'([0-9]+)([KMGT]i)?' if memory else r'([0-9]+)(m)?', str(value))
    if not match:
        raise SeedError('无法核对资源规格，未发布三节点实验。')
    scales = {None: 1, 'Ki': 1 << 10, 'Mi': 1 << 20, 'Gi': 1 << 30, 'Ti': 1 << 40} if memory else {None: 1000, 'm': 1}
    return int(match[1]) * scales[match[2]]


def routing_capacity(limits, resources=()):
    cpu = quantity(limits['cpu'])
    memory = quantity(limits['memory'], memory=True)
    slots, storage = limits['vmCount'], limits['storageGiB']
    for row in resources:
        kind, status, spec = row['kind'], row['status'], row['spec']
        if status == 'deleted' or kind == 'network':
            continue
        if kind == 'volume':
            storage -= spec['diskGiB']
            continue
        if kind == 'vm':
            slots -= 1
            storage -= spec['systemDiskGiB']
        elif kind == 'container':
            spec = spec['profile']
            storage -= spec['diskGiB']
        if status != 'stopped':
            cpu -= quantity(spec['cpu'])
            memory -= quantity(spec['memory'], memory=True)
            if kind == 'task':
                cpu -= 1000
                memory -= 256 << 20
    # Three 1C/2Gi VM disks, 1C/1Gi report container and 5Gi shared volume.
    # Namespace quota also caps limits.cpu/memory for the grader and results sidecar.
    return slots >= 3 and storage >= 70 and cpu >= 6000 and memory >= (8 << 30) + (256 << 20)


def routing_ready(api, pid, hidden_projects):
    # First enrollment gets an independent hidden project. Raising the course
    # pool or payer limits does not increase that project's default ceiling.
    if not routing_capacity(PROJECT_DEFAULTS):
        raise SeedError('未发布三节点实验：新学生独立项目默认额度不足。每个项目需至少 3 台 VM、70 GiB 存储、'
                        '6 CPU、8448 MiB 内存（含评分与结果容器）；仅给付款项目提额无效。')
    primary = unique(api.pages('clusters'), '教学集群')
    if (not primary or primary['status'] != 'ready' or primary['name'] != 'primary'
            or primary['accessBaseUrl'].rstrip('/') != api.base):
        raise SeedError('未发布三节点实验：本站 primary 集群未就绪。')
    cid = identifier(primary)
    caps = api.request(f'clusters/{cid}/capabilities')
    if (caps['clusterId'] != cid or caps['status'] != 'ready'
            or caps['attachedNetworks'] is not True or caps['kubevirt'] is not True):
        raise SeedError('未发布三节点实验：集群的附加网络和 KubeVirt 必须均已就绪。')
    for project in [pid, *hidden_projects]:
        limits = api.request(f'project-limits/{project}')
        if limits['projectId'] != project or not routing_capacity(limits, api.pages('resources', projectId=project)):
            raise SeedError('未发布三节点实验：样例项目或已有学生项目的剩余额度不足。')


def publish_lesson(api, pid, cid, labs, title, make_release):
    lab = api.ensure('experiments', title, {'title': title, 'projectId': pid, 'courseId': cid},
                     unique((item for item in labs if item['title'] == title), title))
    lid = identifier(lab)
    path = f'experiments/{lid}/releases'
    release = make_release(lab['createdAt'])
    if datetime.fromisoformat(release['dueAt'].replace('Z', '+00:00')) <= datetime.now(timezone.utc):
        raise SeedError(f'{title} 已过截止日期；请由教师发布新的开放时间，不自动改写历史版本。')
    api.ensure(path, title + ' · Release', release, unique(api.pages(path), title), release_for=lid)
    print(f'实验：{api.base}/experiments/experiments/{lid}')


def samples(api, ubuntu, images, config):
    grader = builtin(images, 'grader-reference', api.registry)
    xv6 = builtin(images, 'xv6-lab', api.registry, required=False)
    xv6_grader = builtin(images, 'grader-xv6', api.registry, required=False)
    project_name, course_name = 'LabWeaver 样例教学', 'LW 编程入门'
    project = unique((p for p in api.pages('projects') if p['name'] == project_name), project_name)
    course = unique((c for c in api.pages('courses') if c['name'] == course_name), course_name)
    if course and (not project or course['billingProjectId'] != project['id'] or course['archivedAt']):
        raise SeedError('同名课程已归档或绑定其他付款项目，未修改。')
    project_body = {'name': project_name, 'description': f'平台教学样例专用付款项目 [lw-seed-v1:{api.owner}]'}
    if project:
        check_project(project, project_body)
        pid = identifier(project)
        # Supervisor commits before reserving quota. Replay only an incomplete create
        # under the original PAT principal; it will retry the reservation, not create a new project.
        if api.request(f'project-limits/{pid}')['isDefault']:
            project = None
    teaching = teaching_template(ubuntu)
    templates = [teaching]
    lessons = [('C++', teaching, grader), ('C', teaching, grader)]
    if xv6 and xv6_grader:
        lab_template = xv6_template(xv6)
        templates.append(lab_template)
        lessons.append(('xv6', lab_template, xv6_grader))
    else:
        print('未发布 xv6 实验：需要 xv6-lab 和 grader-xv6 两个已就绪的内置镜像。', file=sys.stderr)
    versions = publish_templates(api, templates)
    payer = api.ensure('projects', project_name, project_body, project)
    pid = identifier(payer)
    if project is None:
        check_project(api.request(f'projects/{pid}'), project_body)
    course = api.ensure('courses', course_name, {'name': course_name, 'billingProjectId': pid,
                        'organizationId': None, 'term': '平台样例', 'concurrencyCap': 2}, course)
    cid = identifier(course)
    print(f'课程：{api.base}/experiments/courses/{cid}')
    labs = [lab for lab in api.pages('experiments') if lab['courseId'] == cid]
    for language, environment, grading_image in lessons:
        version = identifier(versions[environment['name']])
        publish_lesson(api, pid, cid, labs, exercise_title(language),
                       partial(exercise, language, version, grading_image['digest']))
    if config.get('routingSample'):
        probe = builtin(images, 'grader-templates', api.registry, required=False)
        try:
            grant = _routing_sample(config, api.stage, probe and probe['digest'])
        except ValueError as error:
            raise SeedError('未发布三节点实验：教学盘、模板版本或评分镜像不满足本阶段受保护授权。') from error
    else:
        grant = None
    if grant:
        from cluster_network_sample import EXERCISE_TITLE, network_release

        body = routing_template(images, grant['imageSha256'], ubuntu)
        version = grant['templateVersionId']
        # A sample run may use an approved immutable version, never create or replace one.
        actual = api.request(f"templates/{version}/versions/{body['version']}")
        check_content(actual, {**body, 'id': version}, body['name'])
        hidden = (identifier(p) for p in api.pages('projects') if p['hidden'] and p['billingProjectId'] == pid)
        routing_ready(api, pid, hidden)
        publish_lesson(api, pid, cid, labs, EXERCISE_TITLE, partial(network_release, version, grant['graderDigest']))
    else:
        print('未发布三节点实验：本阶段未配置受保护的 routingSample 授权。', file=sys.stderr)
    print('下一步：确认付款项目配额与 Credits，教师预览实验，再从课程页邀请学生；学生提交源码后在成绩册发布成绩。')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('kind', choices=('builtin', 'samples'))
    parser.add_argument('--stage', required=True, choices=STAGES)
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument('--vm-image', type=UUID)
    selection.add_argument('--routing-image-sha256')
    parser.add_argument('--check', action='store_true')
    args = parser.parse_args()
    if args.kind != 'builtin' and (args.vm_image or args.routing_image_sha256 is not None):
        raise SeedError('VM 镜像选择参数仅供 seed builtin 使用。')
    if args.routing_image_sha256 is not None and not re.fullmatch('[a-f0-9]{64}', args.routing_image_sha256):
        raise SeedError('--routing-image-sha256 需要 64 位小写十六进制 SHA-256。')
    path = os.environ.get('LABWEAVER_BOOTSTRAP_VARS')
    if not path:
        raise SeedError('LABWEAVER_BOOTSTRAP_VARS is required')
    config = load_config(path)
    api = Portal(Site(config), args.stage, args.check)
    images = list(api.pages('images', limit=None))
    ubuntu = builtin(images, 'ubuntu-24.04', api.registry)
    policies = {p['name']: p['mode'] for p in api.request('egress-policies')['items']}
    if policies.get('offline') != 'none':
        raise SeedError('教学环境要求 offline 出网策略为 none。')
    if args.routing_image_sha256:
        publish_templates(api, [routing_template(images, args.routing_image_sha256, ubuntu)])
        print('仅申领路由教学模板版本，未开启探测或发布实验。')
        return
    if args.kind == 'samples':
        samples(api, ubuntu, images, config)
    else:
        if policies.get('public-web') != 'public':
            raise SeedError('单机开发环境要求 public-web 出网策略。')
        groups = api.request('node-groups')['items']
        xv6 = builtin(images, 'xv6-lab', api.registry, required=False)
        templates = list(builtin_templates(ubuntu,
                         builtin(images, 'ubuntu-24.04-docker', api.registry, required=False),
                         builtin(images, 'ubuntu-24.04-desktop', api.registry, required=False),
                         builtin(images, 'cuda-check', api.registry, required=False),
                         vm_disk(images, args.vm_image), groups))
        torch = builtin(images, PYTORCH, api.registry, required=False)
        verified = pytorch_p40(config, args.stage, torch and torch['digest'])
        torch_template = pytorch_template(torch, verified, groups)
        if torch_template:
            source = 'resources/' + verified['resourceId']
            tested_resource = api.request(source)
            execution = api.request(source + '/executions/' + verified['executionId'])
            if not p40_evidence(verified, images, tested_resource, execution):
                raise SeedError('未发布 PyTorch：研发项目实机测试资源、镜像或执行记录与授权不符。')
            templates.append(torch_template)
        else:
            print('未发布 PyTorch：需本阶段同一镜像 digest、节点组与模式的 P40 实卡验证、明确授权和可用设备。', file=sys.stderr)
        if xv6:
            templates.append(xv6_template(xv6))
        else:
            print('未发布 xv6 模板：缺少已就绪的 xv6-lab 内置镜像。', file=sys.stderr)
        publish_templates(api, templates)
        print(f'模板：{api.base}/workspaces/templates\n创建：{api.base}/workspaces（先选有配额的项目；VM 请先登记 SSH 公钥）')
        if xv6:
            print('xv6：进入容器终端执行 cd /workspace && xv6-start，编辑 student.c 后运行 xv6-test。')
        print('示例任务会在创建工作区时编译并运行 C/C++ 程序，查看任务日志和 sums.txt 工件。')
        print('GPU 环境要求项目已有 GPU 配额。')
        if torch_template:
            print('PyTorch：进入容器终端运行 check-pytorch-p40 复核实卡计算。')
    print('未发布 CTF Web（缺 V1 配套环境和评分镜像）。', file=sys.stderr)


if __name__ == '__main__':
    try:
        main()
    except SeedError as error:
        sys.exit(str(error))
    except (KeyError, ValueError, TypeError, yaml.YAMLError, OSError, http.client.HTTPException) as error:
        # YAML errors can quote protected input lines; HTTP exceptions can contain raw headers.
        sys.exit(f'Seed failed ({type(error).__name__}); check protected files, TLS and the stage API contract.')
