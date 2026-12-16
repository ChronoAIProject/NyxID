#!/usr/bin/env python3
"""Check real HTTP projections with disposable Docker MongoDB fixtures.

Run in the backend container with python3-pymongo, the running server's setup
secret/password, and NYXID_LIVE_DATABASE naming a nyxid_issue* database. Synthetic bots use no provider registration, polling, model calls or paid work.
The failed webhook fixture is enabled only while exercising active-bot lists.
"""
import json
import os
import secrets
import urllib.error
import urllib.parse
import urllib.request
import uuid
from datetime import datetime
from bson import Binary
from bson.decimal128 import Decimal128
from pymongo import MongoClient

BASE = os.environ.get('NYXID_LIVE_BASE_URL', 'http://127.0.0.1:3001').rstrip('/')
DATABASE = os.environ.get('NYXID_LIVE_DATABASE', 'nyxid_issue3262')
if urllib.parse.urlsplit(BASE).hostname not in ('localhost', '127.0.0.1') or not DATABASE.startswith('nyxid_issue'):
    raise SystemExit('Only disposable local issue databases are accepted')
db = MongoClient(os.environ.get('NYXID_LIVE_MONGO_URL', 'mongodb://mongo:27019/?replicaSet=rs0&directConnection=true'))[DATABASE]


def call(method, path, body=None, token=None, statuses=(200,)):
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    request = urllib.request.Request(BASE + path, None if body is None else json.dumps(body).encode(), headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=25) as result:
            status, raw = result.status, result.read()
    except urllib.error.HTTPError as result:
        status, raw = result.code, result.read()
    assert status in statuses, f'{method} {path}: HTTP {status}'
    return json.loads(raw) if raw else None


def run():
    password = os.environ['NYXID_LIVE_PASSWORD']
    email = os.environ.get('NYXID_LIVE_EMAIL', 'org-key-live@example.test')
    call('POST', '/api/v1/auth/setup', {'email': email, 'password': password, 'display_name': 'Local fixture'}, os.environ['NYXID_ADMIN_SETUP_SECRET'], (200, 403))
    admin = call('POST', '/api/v1/auth/login', {'email': email, 'password': password, 'client': 'cli'})['access_token']
    admin_id = call('GET', '/api/v1/users/me', token=admin)['id']
    org = call('POST', '/api/v1/orgs', {'display_name': 'Projection ' + secrets.token_hex(4)}, admin, (200, 201))['id']
    callers = {'admin': admin}
    members = {}
    for role in ('member', 'viewer', 'outsider'):
        email = 'projection-' + secrets.token_hex(5) + '@example.test'
        user = call('POST', '/api/v1/admin/users', {'email': email, 'password': password, 'display_name': role, 'role': 'user'}, admin, (200, 201))['id']
        token = call('POST', '/api/v1/auth/login', {'email': email, 'password': password, 'client': 'cli'})['access_token']
        callers[role] = token
        members[role] = user
        if role != 'outsider':
            invitation = call('POST', '/api/v1/orgs/' + org + '/members', {'user_id': user, 'role': role}, admin, (202,))
            call('POST', '/api/v1/orgs/me/invitations/' + invitation['id'] + '/accept', {}, token)
    now = datetime.utcnow()
    bot_id, channel_id, agent_id = [str(uuid.uuid4()) for _ in range(3)]
    db.channel_bots.insert_one({'_id': bot_id, 'user_id': org, 'platform': 'lark', 'label': 'Projection helper',
        'platform_bot_id': 'provider-identifier', 'platform_bot_username': 'helper', 'credential_source': 'user',
        'bot_token_encrypted': Binary(b''), 'webhook_secret_hash': 'local-unused', 'webhook_registered': False,
        'status': 'failed', 'is_active': False, 'app_id': 'private-business-id', 'connection_id': 'private-connection',
        'poll_cursor': 'private-cursor', 'poll_error_count': 4, 'error': 'private-diagnostic',
        'diagnostics': {'last_webhook_error': {'code': '10005', 'reason': 'private-health-error', 'at': now}, 'consecutive_errors': 2},
        'app_secret_encrypted': Binary(b'fixture'), 'lark_verification_token_encrypted': Binary(b'fixture'),
        'lark_encrypt_key_encrypted': Binary(b'fixture'), 'last_polled_at': now, 'created_at': now, 'updated_at': now})
    db.assistant_agents.insert_one({'_id': agent_id, 'user_id': org, 'kind': 'specialist', 'name': 'fixture',
        'created_by': 'user', 'model': 'fixture', 'grants': {}, 'org_maintainer_user_ids': [], 'created_at': now, 'updated_at': now})
    db.nyxbot_channels.insert_one({'_id': channel_id, 'user_id': admin_id, 'channel_bot_id': bot_id, 'bot_owner_id': org,
        'platform': 'lark', 'bot_label': 'Projection helper', 'transport': 'direct', 'status': 'failed',
        'route_api_key_id': str(uuid.uuid4()), 'agent_id': agent_id, 'org_specialist': {'version': 1, 'org_id': org,
        'revision': str(uuid.uuid4()), 'guests': {'daily_credits': Decimal128('1')}}, 'created_at': now, 'updated_at': now})
    db.org_channel_guest_budgets.insert_one({'_id': channel_id + ':' + now.strftime('%Y-%m-%d'),
        'spent_credits': Decimal128('0.125'), 'reserved_credits': Decimal128('0.25')})
    bot_snapshot = db.channel_bots.find_one({'_id': bot_id})
    checks = []
    path = '/api/v1/channel-bots/' + bot_id
    full = call('GET', path, token=admin)
    assert full['app_id'] == 'private-business-id' and full['connection_id'] == 'private-connection'
    assert full['error'] == 'private-diagnostic' and full['conversations_count'] == 0
    checks.append('organization Admin retains full management detail')
    admin_health = call('GET', path + '/health', token=admin)
    assert admin_health['error'] == 'private-diagnostic' and admin_health['poll_error_count'] == 4
    assert admin_health['diagnostics']['last_webhook_error']['reason'] == 'private-health-error'
    # Platform operators may inspect evidence without owner recovery rights.
    # The restore marker is evidence only; this fixture performs no recovery.
    db.nyxbot_channels.update_one({'_id': channel_id}, {'$set': {'org_restore_claim_id': 'fixture-restore'}})
    platform_health = call('GET', '/api/v1/admin/channel-bots/' + bot_id + '/health', token=admin)
    platform_list = call('GET', '/api/v1/admin/channel-bots?platform=lark', token=admin)
    platform_row = next(row for row in platform_list if row['id'] == bot_id)
    for health in (platform_health, platform_row):
        assert health['can_write'] is False
        assert health['error'] == 'private-diagnostic' and health['poll_error_count'] == 4
        assert health['diagnostics'] == admin_health['diagnostics']
        assert health['recommended_action'] == admin_health['recommended_action']
        assert health['recommended_action_text'] == admin_health['recommended_action_text']
        assert health['nyxbot_restore_state'] == 'in_flight'
        assert 'include_diagnostics' not in health
    checks.append('platform-admin detail and list retain diagnostics and in-flight restore evidence with can_write false')
    for role in ('member', 'viewer'):
        call('GET', '/api/v1/admin/channel-bots/' + bot_id + '/health', token=callers[role], statuses=(403,))
        call('GET', '/api/v1/admin/channel-bots', token=callers[role], statuses=(403,))
    checks.append('Member and Viewer cannot obtain the platform-admin diagnostic projection')
    allowed = {'id', 'platform', 'label', 'platform_bot_username', 'status', 'is_active', 'webhook_registered',
               'user_id', 'created_at', 'updated_at', 'can_manage'}
    for role in ('member', 'viewer'):
        detail = call('GET', path, token=callers[role])
        assert set(detail) == allowed and detail['can_manage'] is False
        assert detail['id'] == bot_id and detail['label'] == full['label']
        checks.append(role + ' receives only the allowlisted bot projection')
        health = call('GET', path + '/health', token=callers[role])
        assert set(health) == {'id', 'platform', 'label', 'platform_bot_username', 'user_id', 'mode', 'status', 'webhook_registered', 'can_write'}
        assert health['can_write'] is False
        # Lists contain only enabled bots. User-credential Lark webhook bots
        # have no polling worker; this failed fixture registers no provider.
        db.channel_bots.update_one({'_id': bot_id}, {'$set': {'is_active': True}})
        try:
            for query in ('?org_id=' + org, '?scope=all'):
                if role == 'viewer' and query.startswith('?org_id='):
                    call('GET', '/api/v1/channel-bots' + query, token=callers[role], statuses=(403,))
                    continue
                listed = call('GET', '/api/v1/channel-bots' + query, token=callers[role])['bots']
                if role == 'viewer' and query == '?scope=all':
                    assert not any(row['id'] == bot_id for row in listed)
                    continue  # Unified inventory retains its existing can_proxy ACL.
                listed = next(row for row in listed if row['id'] == bot_id)
                assert 'credential_source' not in listed and 'gateway_state' not in listed
        finally:
            db.channel_bots.update_one({'_id': bot_id}, {'$set': {'is_active': False}})
        checks.append(role + ' Health and bot list access preserve non-admin projections and existing list ACLs')
        call('PATCH', path, {'label': 'unauthorized'}, callers[role], (403,))
    call('GET', path, token=callers['outsider'], statuses=(404, 403))
    checks.append('outsiders remain refused and non-admin writes remain refused')
    settings = '/api/v1/assistant/nyxagent/channels/' + channel_id + '/org-specialist'
    amounts = {'daily_credits', 'default_daily_credits', 'spent_today_credits', 'reserved_today_credits'}
    admin_view = call('GET', settings, token=admin)
    member_view = call('GET', settings, token=callers['member'])
    assert amounts <= set(admin_view) and not amounts.intersection(member_view)
    assert admin_view['spent_today_credits'] == '0.125' and admin_view['reserved_today_credits'] == '0.25'
    assert member_view['can_manage'] is False and admin_view['can_manage'] is True
    checks.append('Member settings omit amounts and Admin outside maintainer list retains exact amounts and management rights')
    for role in ('viewer', 'outsider'):
        call('GET', settings, token=callers[role], statuses=(403, 404))
    checks.append('Viewer and outsider specialist settings ACLs remain enforced')
    # A transport row can outlive its creator's former Admin role. Its separate
    # personal inventory must apply the current organization rights as well.
    db.feature_flag_overrides.update_one(
        {'flag_key': 'assistant:nyxagent-engine', 'target_kind': 'global'},
        {'$set': {'enabled': True, 'updated_at': now, 'updated_by': admin_id},
         '$setOnInsert': {'_id': str(uuid.uuid4()), 'created_at': now}}, upsert=True)
    inventory = '/api/v1/assistant/nyxagent/channels'
    admin_rows = call('GET', inventory, token=admin)['channel_agents']
    admin_row = next(row for row in admin_rows if row['id'] == channel_id)
    assert admin_row['can_manage'] is False  # Admin is outside the specialist maintainer list.
    assert 'default_daily_credits' in admin_row['org_specialist']
    db.nyxbot_channels.update_one({'_id': channel_id}, {'$set': {'user_id': members['viewer']}})
    viewer_rows = call('GET', inventory, token=callers['viewer'])['channel_agents']
    viewer_row = next(row for row in viewer_rows if row['id'] == channel_id)
    assert viewer_row['can_manage'] is False
    assert not amounts.intersection(viewer_row['org_specialist'])
    checks.append('downgraded transport creator cannot read amounts through personal channel inventory')
    # Missing manager configuration is projected consistently without provider IO.
    manager_id = str(uuid.uuid4())
    manager = dict(bot_snapshot)
    manager.update(_id=manager_id, platform='telegram-new', credential_source='telegram_manager',
                   platform_bot_id='missing-manager', status='active', is_active=True, webhook_registered=True)
    db.channel_bots.insert_one(manager)
    for role in ('admin', 'member', 'viewer'):
        detail = call('GET', '/api/v1/channel-bots/' + manager_id, token=callers[role])
        health = call('GET', '/api/v1/channel-bots/' + manager_id + '/health', token=callers[role])
        assert detail['status'] == health['status'] == 'failed'
        assert not detail['webhook_registered'] and not health['webhook_registered']
        if role == 'viewer':
            call('GET', '/api/v1/channel-bots?org_id=' + org, token=callers[role], statuses=(403,))
        else:
            listed = call('GET', '/api/v1/channel-bots?org_id=' + org, token=callers[role])['bots']
            item = next(row for row in listed if row['id'] == manager_id)
            assert item['status'] == 'failed' and not item['webhook_registered']
    assert db.channel_bots.find_one({'_id': manager_id})['status'] == 'active'
    db.channel_bots.update_one({'_id': manager_id}, {'$set': {'is_active': False}})
    checks.append('missing Telegram manager status is consistent for Admin Member Viewer detail list and Health without changing stored status')
    db.org_memberships.update_one({'org_user_id': org, 'member_user_id': members['member']}, {'$set': {'revoked_at': datetime.utcnow()}})
    call('GET', path, token=callers['member'], statuses=(403, 404))
    call('GET', path + '/health', token=callers['member'], statuses=(403, 404))
    call('GET', settings, token=callers['member'], statuses=(403, 404))
    assert db.channel_bots.find_one({'_id': bot_id}) == bot_snapshot
    checks.append('revocation takes effect on subsequent reads and projection reads preserve the bot record')
    print(json.dumps({'passed': len(checks), 'checks': checks}, indent=2))


if __name__ == '__main__':
    run()
