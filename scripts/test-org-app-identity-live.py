#!/usr/bin/env python3
"""Check shared org-app identity on a running disposable development server.

Run in the server's container/network namespace with Python 3 and OpenSSL.
The server needs NYXID_PROXY_ALLOW_DEV_LOOPBACK=true. Supply matching
NYXID_ADMIN_SETUP_SECRET and generated NYXID_LIVE_PASSWORD through environment.
No production connection or external provider is used; no token is printed.
"""
import base64
import http.server
import json
import os
import secrets
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

BASE = os.environ.get('NYXID_LIVE_BASE_URL', 'http://127.0.0.1:3001').rstrip('/')
if urllib.parse.urlsplit(BASE).hostname not in {'localhost', '127.0.0.1', '::1'}:
    raise SystemExit('Only a local server with disposable data is supported')
AUDIENCE = 'urn:org-app-live:api'
observed = []
expected = {}


def unbase64(value):
    return base64.urlsafe_b64decode(value + '=' * (-len(value) % 4))


def der(tag, value):
    length = len(value)
    size = bytes([length]) if length < 128 else bytes([128 + (length.bit_length()+7)//8]) + length.to_bytes((length.bit_length()+7)//8, 'big')
    return bytes([tag]) + size + value


def verify_identity(token):
    head, body, signature = token.split('.')
    header, claims = json.loads(unbase64(head)), json.loads(unbase64(body))
    assert header['alg'] == 'RS256'
    key = next(k for k in expected['jwks']['keys'] if k['kid'] == header['kid'])
    integers = []
    for name in ('n', 'e'):
        value = unbase64(key[name]).lstrip(b'\x00')
        integers.append(der(2, (b'\x00' if value[0] & 128 else b'') + value))
    public = base64.encodebytes(der(48, b''.join(integers)))
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root/'public.pem').write_bytes(b'-----BEGIN RSA PUBLIC KEY-----\n' + public + b'-----END RSA PUBLIC KEY-----\n')
        (root/'message').write_bytes((head + '.' + body).encode())
        (root/'signature').write_bytes(unbase64(signature))
        result = subprocess.run(['openssl', 'dgst', '-sha256', '-verify', str(root/'public.pem'), '-signature', str(root/'signature'), str(root/'message')], capture_output=True)
        assert result.returncode == 0, 'Invalid identity signature'
    assert claims['sub'] == expected['subject']
    assert claims['nyx_service_id'] == expected['service']
    assert claims['iss'] == expected['issuer'] and claims['aud'] == AUDIENCE
    assert claims['iat'] <= time.time() < claims['exp'] <= claims['iat'] + 60


class App(http.server.BaseHTTPRequestHandler):
    def do_PUT(self):
        self.rfile.read(int(self.headers.get('Content-Length', '0')))
        try:
            verify_identity(self.headers.get('X-NyxID-Identity-Token', ''))
            assert self.headers.get('Authorization') == expected['bearer']
            observed.append(self.path)
            status, payload = 200, b'{"verified":true}'
        except Exception:
            status, payload = 401, b'{"verified":false}'
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_):
        pass


def call(method, path, body=None, token=None, statuses=(200,)):
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    req = urllib.request.Request(BASE + path, None if body is None else json.dumps(body).encode(), headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=20) as r:
            status, raw = r.status, r.read()
    except urllib.error.HTTPError as r:
        status, raw = r.code, r.read()
    result = json.loads(raw) if raw else None
    assert status in statuses, f'{method} {path}: HTTP {status}'
    return result


def run():
    suffix = secrets.token_hex(4)
    password = os.environ['NYXID_LIVE_PASSWORD']
    admin_email = os.environ.get('NYXID_LIVE_EMAIL', 'org-key-live@example.test')
    call('POST', '/api/v1/auth/setup', {'email': admin_email, 'password': password, 'display_name': 'Local fixture'}, os.environ['NYXID_ADMIN_SETUP_SECRET'], (200, 403))
    admin = call('POST', '/api/v1/auth/login', {'email': admin_email, 'password': password, 'client': 'cli'})['access_token']
    member_email = 'org-app-' + suffix + '@example.test'
    member = call('POST', '/api/v1/admin/users', {'email': member_email, 'password': password, 'display_name': 'Member fixture', 'role': 'user'}, admin, (200, 201))['id']
    human = call('POST', '/api/v1/auth/login', {'email': member_email, 'password': password, 'client': 'cli'})['access_token']
    org = call('POST', '/api/v1/orgs', {'display_name': 'Org app ' + suffix}, admin, (200, 201))['id']
    invitation = call('POST', '/api/v1/orgs/' + org + '/members', {'user_id': member, 'role': 'member'}, admin, (202,))
    call('POST', '/api/v1/orgs/me/invitations/' + invitation['id'] + '/accept', {}, human)
    fixture = http.server.ThreadingHTTPServer(('127.0.0.1', 0), App)
    threading.Thread(target=fixture.serve_forever, daemon=True).start()
    destination = f'http://127.0.0.1:{fixture.server_port}'
    slug = 'org-app-' + suffix
    catalog = call('POST', '/api/v1/services', {'name': 'Org app fixture', 'slug': slug, 'base_url': destination, 'auth_method': 'none', 'visibility': 'public', 'forward_access_token': True}, admin, (200, 201))['id']
    shared = call('POST', '/api/v1/keys', {'service_slug': slug, 'label': 'Shared app', 'target_org_id': org}, admin, (200, 201))
    connection = shared['id']
    call('PUT', '/api/v1/user-services/' + connection, {'identity_propagation_mode': 'jwt', 'identity_jwt_audience': AUDIENCE, 'forward_access_token': True}, admin)
    # Isolate destination admission from the member's implicit write approval.
    call('PUT', '/api/v1/approvals/service-configs/' + connection + '?org_id=' + org, {'approval_required': False}, admin)
    callers = [('CLI bearer', human)]
    for number in range(2):
        key = call('POST', '/api/v1/api-keys', {'name': 'Bridge ' + str(number), 'scopes': 'proxy', 'allowed_service_ids': [connection], 'allow_all_services': False, 'allow_all_nodes': False}, human, (200, 201))['full_key']
        callers.append(('Agent Key ' + str(number+1), key))
    expected.update(subject=member, service=catalog, issuer=call('GET', '/.well-known/openid-configuration')['issuer'], jwks=call('GET', '/.well-known/jwks.json'))
    proxy = '/api/v1/proxy/s/' + shared['slug'] + '/events'
    checks = []
    def rejected(label, token):
        before = len(observed)
        result = call('PUT', proxy, {}, token, (403,))
        assert result['error_code'] == 1002 and 'destination' in result['message'].lower()
        assert len(observed) == before
        checks.append(label + ' rejected before downstream')
    for label, token in callers:
        rejected(label, token)
    approval = {'approved': True, 'destination_url': destination}
    call('PUT', '/api/v1/services/' + catalog, {'approve_caller_token_destination': approval}, human, (403,))
    checks.append('organization member cannot grant platform destination approval')
    call('PUT', '/api/v1/services/' + catalog, {'approve_caller_token_destination': approval}, admin)
    for label, token in callers:
        expected['bearer'] = 'Bearer ' + token
        assert call('PUT', proxy, {}, token)['verified']
        checks.append(label + ' exact approval preserves signed identity and bearer')
    approval['approved'] = False
    call('PUT', '/api/v1/services/' + catalog, {'approve_caller_token_destination': approval}, admin)
    for label, token in callers:
        rejected(label + ' after revocation', token)
    call('PUT', '/api/v1/user-services/' + connection, {'forward_access_token': False}, admin)
    expected['bearer'] = None
    for label, token in callers:
        assert call('PUT', proxy, {}, token)['verified']
        checks.append(label + ' identity-only keeps service ID without releasing bearer')
    assert len(observed) == 6
    print(json.dumps({'checks': checks, 'passed': len(checks), 'downstream_calls': len(observed)}, indent=2))
    fixture.shutdown()


if __name__ == '__main__':
    run()
