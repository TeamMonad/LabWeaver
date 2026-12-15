"""Build the offline routing sample. Only the portal can authorize a release."""
from datetime import datetime, timedelta
import re
import sys
from uuid import UUID


TEMPLATE_NAME = '三节点路由 · Ubuntu 24.04'
EXERCISE_TITLE = '三节点路由：为客户端配置静态路由'


def _skip(reason):
    print(f'未生成三节点路由模板：{reason}', file=sys.stderr)
    return None


def _member(name, kind, spec, dependencies=()):
    return {'name': name, 'kind': kind, 'spec': spec, 'deletePolicy': 'delete',
            'guestSupportsVirtiofs': False, 'dependsOn': list(dependencies)}


def _vm(name, image, *subnets):
    # No volume, static login key, command or guest-provided evidence. The
    # managed guest and its role are independently approved by Resource.
    return _member(name, 'vm', {
        'imageId': image, 'cpu': 1, 'memory': '2Gi', 'systemDiskGiB': 20,
        'firmware': 'bios', 'start': True, 'sshAuthorizedKeys': [], 'egressPolicy': 'offline',
        'interfaces': [{'name': subnet, 'networkName': subnet} for subnet in subnets],
    }, subnets)


def network_template(disk, *, verified_vm_image, report_image):
    """An explicit administrator digest permits reserving a template ID, not grading."""
    if not isinstance(verified_vm_image, str) or not re.fullmatch('[0-9a-f]{64}', verified_vm_image):
        return _skip('请用 --routing-image-sha256 指定管理员核准的专用 Ubuntu 24.04 教学磁盘摘要。')
    if not disk or disk.get('kind') != 'vm_disk' or disk.get('status') != 'ready' or disk.get('projectId') is not None:
        return _skip('请先上传已核准的公共教学 VM 磁盘并等待就绪。')
    upload = disk.get('source', {}).get('upload', {})
    if (upload.get('format') not in ('qcow2', 'raw') or upload.get('sha256') != verified_vm_image
            or disk.get('digest') != 'sha256:' + verified_vm_image):
        return _skip('教学磁盘上传摘要及平台核验 digest 必须和管理员指定的 SHA-256 一致。')
    caps = disk.get('vmCapabilities') or {}
    if caps.get('defaultUser') != 'lw-student' or caps.get('guestAgent') is not False:
        return _skip('需要 lw-student 限权教学镜像、guestAgent=false；普通 cloudimg 或通用 VM 不可替代。')
    if not 0 < (disk.get('sizeBytes') or 0) <= 20 << 30:
        return _skip('请检查磁盘大小，并使用不超过 20 GiB 的已核准教学盘。')
    if (not report_image or report_image.get('kind') != 'container' or report_image.get('status') != 'ready'
            or report_image.get('projectId') is not None
            or report_image.get('source', {}).get('builtin', {}).get('name') != 'ubuntu-24.04'
            or not re.fullmatch(r'[^/]+/labweaver/ubuntu-24\.04@sha256:[a-f0-9]{64}', report_image.get('digest') or '')):
        return _skip('报告容器需要本站已就绪的 ubuntu-24.04 内置镜像及完整 digest。')
    image = str(UUID(disk['imageId']))
    report = str(UUID(report_image['imageId']))
    return {'name': TEMPLATE_NAME, 'version': '2', 'visibility': 'platform', 'ownerId': None,
            'parameters': {}, 'sharedDirectory': {'sizeGiB': 5, 'backing': 'local'},
            'resources': [
                _member('lan-a', 'network', {'subnet': {'cidr': '192.168.40.0/24', 'gateway': '192.168.40.1'}}),
                _member('lan-b', 'network', {'subnet': {'cidr': '192.168.50.0/24', 'gateway': '192.168.50.1'}}),
                _vm('client', image, 'lan-a'),
                _vm('router', image, 'lan-a', 'lan-b'),
                _vm('server', image, 'lan-b'),
                _member('report', 'container', {'profile': {
                    'name': 'ubuntu-24.04', 'imageId': report, 'cpu': '1', 'memory': '1Gi',
                    'diskGiB': 5, 'maxTimeoutSeconds': 3600, 'sudo': False,
                    'dockerMode': 'none', 'egressPolicy': 'offline',
                }}),
            ]}


def network_release(template_id, grader_image, created_at):
    """Build a release only after deployment approval and quota preflight."""
    if not re.fullmatch(r'[^/]+/labweaver/grader-templates@sha256:[a-f0-9]{64}', grader_image or ''):
        raise ValueError('三节点路由需要本站核准的 grader-templates 完整 digest。')
    opened = datetime.fromisoformat(created_at.replace('Z', '+00:00'))
    due = opened + timedelta(days=365)
    return {
        'title': EXERCISE_TITLE, 'templateVersionId': str(UUID(str(template_id))),
        'instructions': '''在此离线教学工作区内完成以下任务。client 和 router 接入 lan-a（192.168.40.0/24），router 和 server 接入 lan-b（192.168.50.0/24）。路由器在两侧的地址分别为 192.168.40.2 和 192.168.50.2；client 与 server 在各自子网的地址均为 .3。

1. 先登记个人 SSH 公钥，再开始实验。在工作区中找到 client 的资源 ID。使用 lw vm ssh CLIENT -- -l lw-student route show 查看路由（将 CLIENT 替换为该 ID）。此教学帐户只提供受限路由操作，不提供通用 shell。
2. 为 client 添加到 lan-b 的静态路由，下一跳为 router 的 lan-a 地址。使用 route add 目标网段 via 下一跳，完成后再用 route show 复核。需要重做时使用 route clear。
3. 在 report 容器的 /workspace/report.txt 中说明选择该下一跳的原因，只提交 report.txt。报告不是自动判分证据，平台只读核验本次作业的受管路由配置；无法核验时交教师复核。''',
        'materials': [], 'assignmentMode': 'individual', 'opensAt': created_at,
        'dueAt': due.isoformat(timespec='milliseconds').replace('+00:00', 'Z'), 'lateUntil': None,
        'piEnabled': False, 'piModelSettings': None, 'rubric': [], 'gradeVisibility': 'after_release',
        'evalLimit': 10, 'graderTemplate': 'vm_probe',
        'grader': {'image': grader_image, 'argv': ['python3', '/opt/lw-probe.py'],
                   'resources': {'cpu': '1', 'memory': '1Gi', 'gpu': None}, 'timeoutSeconds': 60,
                   'inputPaths': ['report.txt'], 'resultPath': 'result.json'},
    }
