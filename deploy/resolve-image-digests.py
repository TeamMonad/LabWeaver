#!/usr/bin/env python3
"""Resolve explicit upstream OCI tags read-only for review into versions.lock.yml."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

ACCEPT = ', '.join(('application/vnd.oci.image.index.v1+json', 'application/vnd.docker.distribution.manifest.list.v2+json', 'application/vnd.oci.image.manifest.v1+json', 'application/vnd.docker.distribution.manifest.v2+json'))

def resolve(image):
    registry, name = image.split('/', 1)
    repository, tag = name.rsplit(':', 1)
    if not tag or tag == 'latest' or '@' in image:
        raise ValueError('provide an explicit version tag, never latest')
    url = 'https://' + registry + '/v2/' + repository + '/manifests/' + urllib.parse.quote(tag, safe='')
    headers = {'Accept': ACCEPT}
    try:
        response = urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=90)
    except urllib.error.HTTPError as error:
        if error.code != 401:
            raise
        scheme, params = error.headers['WWW-Authenticate'].split(' ', 1)
        if scheme.lower() != 'bearer':
            raise ValueError('unsupported registry authentication challenge')
        values = dict(re.findall(r'(\w+)="([^"]*)"', params))
        realm = values.pop('realm')
        with urllib.request.urlopen(realm + '?' + urllib.parse.urlencode(values), timeout=90) as auth:
            credentials = json.load(auth)
        headers['Authorization'] = 'Bearer ' + credentials.get('token', credentials.get('access_token', ''))
        response = urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=90)
    with response:
        body = response.read()
        digest = response.headers.get('Docker-Content-Digest', 'sha256:' + hashlib.sha256(body).hexdigest())
        if digest != 'sha256:' + hashlib.sha256(body).hexdigest():
            raise ValueError('registry manifest content digest mismatch')
        return {'source': image, 'image': registry + '/' + repository + '@' + digest}

with ThreadPoolExecutor(max_workers=8) as executor:
    print(json.dumps(list(executor.map(resolve, sys.argv[1:])), indent=2))
