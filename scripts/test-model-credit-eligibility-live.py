#!/usr/bin/env python3
"""Exercise the running Docker server and replica set with disposable data.

Start the server with BILLING_ENABLED=true, CHAIN_VERIFY_INTERVAL_SECS=0,
NYXID_PROXY_ALLOW_DEV_LOOPBACK=true and LAGO_API_URL pointing to this driver's
GET-only fixture at http://127.0.0.1:18080/api/v1. Provide its normal
admin setup secret/password via environment. No external provider is contacted.
Run inside the backend container with the distribution python3-pymongo package.
"""
import base64
import copy
import http.server
import json
import os
import secrets
import subprocess
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from datetime import datetime, timedelta
from bson.decimal128 import Decimal128
from pymongo import MongoClient

BASE = os.environ.get('NYXID_LIVE_BASE_URL', 'http://127.0.0.1:3001').rstrip('/')
DATABASE = os.environ.get('NYXID_LIVE_DATABASE', 'nyxid_issue3262')
db = MongoClient(os.environ.get('NYXID_LIVE_MONGO_URL', 'mongodb://mongo:27019/?replicaSet=rs0&directConnection=true'))[DATABASE]
if urllib.parse.urlsplit(BASE).hostname not in ('127.0.0.1', 'localhost') or not DATABASE.startswith('nyxid_issue'):
    raise SystemExit('Only the named disposable local issue databases are accepted')
COUNTRY_TAX = os.environ.get("BILLING_AUTO_SG_GST_TAX_ASSIGNMENT", "false").lower() == "true"
provider_calls = []
model_calls = []
fail_entitlement = False
reset_observation_limits = True


class Provider(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        provider_calls.append(('GET', self.path))
        if fail_entitlement:
            self.send_response(503)
            self.end_headers()
            return
        payload = json.dumps({'entitlements': [{'code': 'all_services'}]}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_POST(self):
        provider_calls.append(('POST', self.path))
        self.send_response(405)
        self.end_headers()

    def log_message(self, *_args):
        pass


class Model(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        model_calls.append(self.path)
        self.rfile.read(int(self.headers.get('Content-Length', '0')))
        payload = json.dumps({'id': 'local', 'choices': [{'message': {'role': 'assistant', 'content': 'ok'}, 'finish_reason': 'stop'}],
                              'usage': {'prompt_tokens': 1, 'completion_tokens': 1, 'total_tokens': 2}}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_args):
        pass


def call(method, path, body=None, token=None, statuses=(200,)):
    # Independent cases reset only this disposable database's observation
    # counters. Dedicated limiter cases below explicitly disable this reset.
    if path == '/api/v1/llm/credit-eligibility' and reset_observation_limits:
        db.coordination_rate_windows.delete_many({'namespace': {'$in': [
            'model_credit_owner', 'model_credit_credential']}})
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    req = urllib.request.Request(BASE + path, None if body is None else json.dumps(body).encode(), headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=25) as response:
            status, raw = response.status, response.read()
    except urllib.error.HTTPError as response:
        status, raw = response.code, response.read()
    assert status in statuses, f'{method} {path}: HTTP {status}'
    if not raw:
        return None
    try:
        return json.loads(raw)
    except json.JSONDecodeError:
        # Axum's JSON extractor rejects malformed/unknown fields with text.
        # The expected error status is asserted above; success stays JSON-only.
        if status >= 400:
            return None
        raise


def snapshot():
    names = ['billing_wallet', 'billing_rate_cache', 'billing_tax_profiles', 'credit_grants',
             'usage_allowances', 'usage_allowance_periods', 'usage_meter', 'billing_ledger', 'user_api_keys',
             'billing_profiles', 'billing_country_tax_states']
    return {name: list(db[name].find({}).sort('_id', 1)) for name in names}


def delegated_fixture(reference, scope, services):
    """Sign local test claims; the actual HTTP middleware verifies the token."""
    def encode(value):
        return base64.urlsafe_b64encode(value).rstrip(b'=')
    head, body, _ = reference.split('.')
    header = json.loads(base64.urlsafe_b64decode(head + '=' * (-len(head) % 4)))
    original = json.loads(base64.urlsafe_b64decode(body + '=' * (-len(body) % 4)))
    now = int(time.time())
    claims = {name: original[name] for name in ('sub', 'iss', 'aud')}
    claims.update(iat=now, exp=now + 300, jti=str(uuid.uuid4()), token_type='access',
                  scope=scope, delegated=True, delegation_origin='service',
                  act={'sub': 'local-eligibility-fixture'}, allowed_service_ids=services,
                  allow_all_services=False, allowed_node_ids=[], allow_all_nodes=False)
    message = encode(json.dumps(header).encode()) + b'.' + encode(json.dumps(claims).encode())
    signature = subprocess.run(['openssl', 'dgst', '-sha256', '-sign', os.environ['JWT_PRIVATE_KEY_PATH']],
                               input=message, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True).stdout
    return (message + b'.' + encode(signature)).decode()


def run():
    global fail_entitlement, reset_observation_limits
    downstream = http.server.ThreadingHTTPServer(('127.0.0.1', 18081), Model)
    threading.Thread(target=downstream.serve_forever, daemon=True).start()
    suffix = secrets.token_hex(4)
    password = os.environ['NYXID_LIVE_PASSWORD']
    email = os.environ.get('NYXID_LIVE_EMAIL', 'org-key-live@example.test')
    call('POST', '/api/v1/auth/setup', {'email': email, 'password': password, 'display_name': 'Local fixture'}, os.environ['NYXID_ADMIN_SETUP_SECRET'], (200, 403))
    human = call('POST', '/api/v1/auth/login', {'email': email, 'password': password, 'client': 'cli'})['access_token']
    owner = call('GET', '/api/v1/users/me', token=human)['id']
    slug = 'eligibility-' + suffix
    service = call('POST', '/api/v1/services', {'name': 'Eligibility fixture', 'slug': slug,
                   'base_url': 'http://127.0.0.1:18081', 'auth_method': 'bearer', 'visibility': 'public',
                   'service_category': 'connection', 'inference': {'wire_protocol': 'openai_completions', 'model_list': False, 'realtime': False}}, human, (200, 201))['id']
    connection = call('POST', '/api/v1/keys', {'service_slug': slug, 'label': 'Eligibility model', 'credential': secrets.token_urlsafe(24)}, human, (200, 201))['id']
    key = call('POST', '/api/v1/api-keys', {'name': 'Eligibility scope', 'scopes': 'proxy', 'allowed_service_ids': [connection], 'allow_all_services': False, 'allow_all_nodes': False}, human, (200, 201))['full_key']
    wrong_key = call('POST', '/api/v1/api-keys', {'name': 'Wrong service', 'scopes': 'proxy', 'allowed_service_ids': [], 'allow_all_services': False, 'allow_all_nodes': False}, human, (200, 201))['full_key']
    code = 'platform_svc_' + slug + '_byok'
    now = datetime.utcnow()
    previous_wallet = db.billing_wallet.find_one({'owner_id': owner}, {'_id': 1})
    wallet_id = previous_wallet['_id'] if previous_wallet else str(uuid.uuid4())
    previous_tax = db.billing_tax_profiles.find_one({'owner_id': owner}, {'_id': 1})
    tax_id = previous_tax['_id'] if previous_tax else str(uuid.uuid4())
    previous_flag = db.feature_flag_overrides.find_one({'flag_key': 'experimental:billing', 'target_kind': 'global'}, {'_id': 1})
    flag_id = previous_flag['_id'] if previous_flag else str(uuid.uuid4())
    db.downstream_services.update_one({'_id': service}, {'$set': {'billing': {'platform_billable': True, 'byok_pricing': {
        'metric': 'tokens', 'credits_per_unit': '0.000001', 'lago_metric_code': code, 'sync_status': 'synced',
        'components': [], 'operations': [], 'model_prices': []}}}})
    db.billing_rate_cache.replace_one({'_id': code + ':*'}, {'_id': code + ':*', 'lago_metric_code': code,
        'credits_per_unit_micros': 1, 'credits_per_unit_pico': 1000000, 'synced_at': now}, upsert=True)
    db.billing_wallet.replace_one({'owner_id': owner}, {'_id': wallet_id, 'owner_id': owner, 'lago_customer_id': owner,
        'lago_wallet_id': wallet_id, 'lago_subscription_id': 'eligibility-plan', 'plan_kind': 'prepaid',
        'balance_credits': Decimal128('10'), 'reserved_credits': Decimal128('1'), 'pending_lago_debits': Decimal128('0'),
        'pending_topup_expiry_credits': Decimal128('0'), 'pending_transfer_out_credits': Decimal128('0'),
        'overdraft_cap_credits': Decimal128('0'), 'has_payment_instrument': False, 'suspended': False,
        'collection_state': 'good', 'balance_synced_at': now, 'created_at': now, 'updated_at': now}, upsert=True)
    db.billing_tax_profiles.replace_one({'owner_id': owner}, {'_id': tax_id, 'owner_id': owner,
        'subscription_id': 'eligibility-plan', 'plan_code': 'test', 'billing_entity_code': 'test',
        'default_taxes': [], 'metric_taxes': {}, 'fingerprint': 'local-zero-tax', 'fetched_at': now, 'revision': 0}, upsert=True)
    db.feature_flag_overrides.replace_one({'flag_key': 'experimental:billing', 'target_kind': 'global'},
        {'_id': flag_id, 'flag_key': 'experimental:billing', 'target_kind': 'global', 'enabled': False,
         'created_at': now, 'updated_at': now, 'updated_by': owner}, upsert=True)
    # Enable only the fixture's already-provisioned owner. A global rollout
    # admits unrelated wallet-setup jobs from earlier acceptance journeys and
    # makes their provider POSTs race the query's read-only GET assertion.
    db.feature_flag_overrides.update_one(
        {'flag_key': 'experimental:billing', 'target_kind': 'user', 'target_key': owner, 'org_user_id': None},
        {'$set': {'enabled': True, 'updated_at': now, 'updated_by': owner},
         '$setOnInsert': {'_id': str(uuid.uuid4()), 'created_at': now}}, upsert=True)
    provider = http.server.ThreadingHTTPServer(('0.0.0.0', 18080), Provider)
    threading.Thread(target=provider.serve_forever, daemon=True).start()
    db.billing_migrations.update_one({'_id': 'exact-v2'}, {'$set': {'completed_at': now}}, upsert=True)
    message = {'model': 'fixture-model', 'messages': [{'role': 'user', 'content': 'hello'}]}
    query = {'version': 1, 'connection_id': connection, 'protocol': 'openai_chat', 'model': 'fixture-model',
             'maximum_credits': '0.25', 'request_body': json.dumps(message)}
    checks = []
    if os.environ.get('BILLING_EXPECT_DISABLED') == 'true':
        before = snapshot()
        observed = call('POST', '/api/v1/llm/credit-eligibility', query, key)
        assert observed['status'] == 'unsupported' and observed['reason'] == 'billing_not_required', observed
        assert snapshot() == before and not model_calls and not provider_calls
        # Disabled billing must not depend on price synchronization/readiness.
        db.downstream_services.update_one({'_id': service}, {'$set': {'billing.byok_pricing.sync_status': 'pending'}})
        db.billing_rate_cache.delete_many({})
        unavailable_price_before = snapshot()
        observed = call('POST', '/api/v1/llm/credit-eligibility', query, key)
        assert (observed['status'], observed['reason']) == ('unsupported', 'billing_not_required'), observed
        assert snapshot() == unavailable_price_before and not model_calls and not provider_calls
        print(json.dumps({'passed': 1, 'checks': ['disabled billing is unsupported without financial/provider effects'], 'model_calls': 0}, indent=2))
        provider.shutdown()
        downstream.shutdown()
        return
    if COUNTRY_TAX:
        held_before = snapshot()
        held = call('POST', '/api/v1/llm/credit-eligibility', query, key)
        assert held['status'] == 'temporarily_unverifiable' and held['reason'] == 'tax_unavailable'
        assert snapshot() == held_before
        assert not model_calls
        # Persist local ready evidence; the observation must only read it.
        profile = db.billing_profiles.find_one({'owner_id': owner})
        profile_id = profile['_id'] if profile else str(uuid.uuid4())
        db.billing_profiles.replace_one({'owner_id': owner}, {'_id': profile_id, 'owner_id': owner,
            'version': 1, 'customer_type': 'individual', 'address': {'country': 'SG'},
            'source': 'local-fixture', 'updated_at': now, 'lago_sync_status': 'synced',
            'lago_synced_version': 1, 'lago_synced_at': now,
            'sync_claim_until': None, 'sync_next_retry_at': None, 'sync_retry_count': 0}, upsert=True)
        state = db.billing_country_tax_states.find_one({'owner_id': owner})
        state_id = state['_id'] if state else str(uuid.uuid4())
        db.billing_country_tax_states.replace_one({'owner_id': owner}, {'_id': state_id, 'owner_id': owner,
            'status': 'ready', 'reason': 'local-fixture', 'revision': 1, 'lago_customer_id': owner,
            'evaluated_profile_version': 1, 'country': 'SG', 'verified_country': 'SG',
            'effective_tax_fingerprint': 'local-zero-tax', 'attempts': 0, 'updated_at': now}, upsert=True)
        ready_before = snapshot()
        assert call('POST', '/api/v1/llm/credit-eligibility', query, key)['status'] == 'eligible'
        assert snapshot() == ready_before
        for fields in ({'status': 'country_change_review_required'},
                       {'evaluated_profile_version': 0}, {'effective_tax_fingerprint': 'different-tax'}):
            db.billing_country_tax_states.update_one({'owner_id': owner}, {'$set': fields})
            pending_before = snapshot()
            pending = call('POST', '/api/v1/llm/credit-eligibility', query, key)
            assert pending['status'] == 'temporarily_unverifiable' and pending['reason'] == 'tax_unavailable'
            assert snapshot() == pending_before
            db.billing_country_tax_states.update_one({'owner_id': owner}, {'$set': {
                'status': 'ready', 'evaluated_profile_version': 1, 'effective_tax_fingerprint': 'local-zero-tax'}})
        checks.append('country tax flag requires matching ready profile and fingerprint without writes')
    before = snapshot()
    first = call('POST', '/api/v1/llm/credit-eligibility', query, key)
    assert first['status'] == 'eligible' and first['pricing_revision'].startswith('sha256:')
    assert set(first) == {'version', 'status', 'reason', 'observed_at', 'maximum_credits', 'pricing_revision'}
    checks.append('eligible scoped query exposes no balance, payer or credential')
    assert snapshot() == before
    checks.append('eligible query leaves financial, request and credential state byte-equivalent')
    delegated = delegated_fixture(human, 'proxy', [connection])
    assert call('POST', '/api/v1/llm/credit-eligibility', query, delegated)['status'] == 'eligible'
    for restricted in (delegated_fixture(human, 'openid', [connection]),
                       delegated_fixture(human, 'proxy', [])):
        call('POST', '/api/v1/llm/credit-eligibility', query, restricted, (403,))
    assert snapshot() == before
    checks.append('real delegated-token authentication enforces proxy scope and exact service restrictions')
    query['maximum_credits'] = '10'
    insufficient = call('POST', '/api/v1/llm/credit-eligibility', query, key)
    assert insufficient['status'] == 'insufficient' and insufficient['pricing_revision'] == first['pricing_revision']
    assert snapshot() == before
    checks.append('confirmed insufficiency subtracts existing hold and makes no writes')
    call('POST', '/api/v1/llm/credit-eligibility', query, wrong_key, (403,))
    checks.append('ungranted service has no funding response')
    query['protocol'] = 'unknown'
    assert call('POST', '/api/v1/llm/credit-eligibility', query, key)['status'] == 'unsupported'
    query['protocol'] = 'openai_chat'
    fail_entitlement = True
    assert call('POST', '/api/v1/llm/credit-eligibility', query, key)['status'] == 'temporarily_unverifiable'
    fail_entitlement = False
    checks.append('unsupported routes and provider outages are distinct from insufficiency')
    # Raw JSON rejects payer selectors; no query grants dispatch authority.
    call('POST', '/api/v1/llm/credit-eligibility', {**query, 'payer_id': owner}, key, (400, 422))
    assert snapshot() == before
    assert provider_calls and all(method == 'GET' for method, _ in provider_calls)
    checks.append('all observations preserve state and only read provider entitlements')
    query['maximum_credits'] = '0.0000001'
    below_minimum = call('POST', '/api/v1/llm/credit-eligibility', query, key)
    assert below_minimum['status'] == 'unsupported'
    assert below_minimum['reason'] == 'ceiling_below_admission_minimum'
    for invalid in ('0', '-1', '1000000.000000000001', '0.0000000000001'):
        call('POST', '/api/v1/llm/credit-eligibility', {**query, 'maximum_credits': invalid}, key, (400, 422))
    assert snapshot() == before
    checks.append('admission minimum, positive range and picocredit precision are enforced without financial writes')
    # Nine available wallet Credits fund exactly six net Credits at 50% tax.
    db.billing_tax_profiles.update_one({'owner_id': owner}, {'$set': {'default_taxes': [
        {'code': 'fixture-tax', 'name': 'Local fixture tax', 'rate_percent': Decimal128('50')} ]}})
    taxed_before = snapshot()
    query['maximum_credits'] = '6'
    assert call('POST', '/api/v1/llm/credit-eligibility', query, key)['status'] == 'eligible'
    query['maximum_credits'] = '6.000000000001'
    taxed_excess = call('POST', '/api/v1/llm/credit-eligibility', query, key)
    assert taxed_excess['status'] == 'insufficient', taxed_excess
    assert snapshot() == taxed_before
    db.billing_tax_profiles.update_one({'owner_id': owner}, {'$set': {'default_taxes': []}})
    checks.append('wallet share includes exact tax and distinguishes a one-picocredit boundary without writes')
    # An exact service ceiling on a grant cannot be replaced by its global total.
    grant_id = str(uuid.uuid4())
    db.billing_wallet.update_one({'owner_id': owner}, {'$set': {'balance_credits': Decimal128('0'), 'reserved_credits': Decimal128('0')}})
    db.credit_grants.insert_one({'_id': grant_id, 'batch_id': grant_id, 'recipient_user_id': owner,
        'target_kind': 'selected_users', 'amount_credits': 2, 'amount': Decimal128('2'), 'remaining': Decimal128('2'),
        'reserved': Decimal128('0'), 'scope': {'service_ids': [service]}, 'granted_by': owner, 'status': 'active',
        'service_limits': [{'key': 'bounded', 'service_ids': [service], 'service_slugs': [], 'limit': Decimal128('0.1'),
                            'consumed': Decimal128('0'), 'reserved': Decimal128('0')}],
        'issued_ledgered_at': now, 'created_at': now, 'updated_at': now})
    if COUNTRY_TAX:
        db.billing_country_tax_states.update_one({'owner_id': owner}, {'$set': {'status': 'country_change_review_required'}})
    grant_before = snapshot()
    query['maximum_credits'] = '0.25'
    assert call('POST', '/api/v1/llm/credit-eligibility', query, key)['status'] == 'insufficient'
    query['maximum_credits'] = '0.1'
    assert call('POST', '/api/v1/llm/credit-eligibility', query, key)['status'] == 'eligible'
    assert snapshot() == grant_before
    checks.append('grant-only funding honors exact allocation service ceilings without writes')
    if COUNTRY_TAX:
        db.billing_country_tax_states.update_one({'owner_id': owner}, {'$set': {'status': 'ready'}})
    db.credit_grants.delete_one({'_id': grant_id})
    db.billing_wallet.update_one({'owner_id': owner}, {'$set': {'balance_credits': Decimal128('10'), 'reserved_credits': Decimal128('1')}})
    db.billing_tax_profiles.update_one({'owner_id': owner}, {'$set': {'fetched_at': now - timedelta(days=1)}})
    query['maximum_credits'] = '0.25'
    stale_before = snapshot()
    assert call('POST', '/api/v1/llm/credit-eligibility', query, key)['status'] == 'temporarily_unverifiable'
    assert snapshot() == stale_before
    db.billing_tax_profiles.update_one({'owner_id': owner}, {'$set': {'fetched_at': datetime.utcnow()}})
    checks.append('stale tax remains temporarily unverifiable without a provider refresh')
    # Dispatch uses the same scoped connection and exact cached lane rate.
    call('PUT', '/api/v1/approvals/service-configs/' + connection, {'approval_required': False}, human)
    proxy = '/api/v1/proxy/s/' + slug + '/v1/chat/completions'
    message = {'model': 'fixture-model', 'messages': [{'role': 'user', 'content': 'hello'}]}
    assert call('POST', proxy, message, key)['choices'][0]['message']['content'] == 'ok'
    # The response can arrive before asynchronous usage finalization. Let that
    # real settlement finish before mutating the disposable wallet fixture or
    # attributing any concurrent finalization write to the observation.
    deadline = time.monotonic() + 20
    while True:
        finished = list(db.usage_meter.find({'user_service_id': connection}))
        wallet = db.billing_wallet.find_one({'owner_id': owner})
        if finished and all(row.get('released') and row.get('funding', {}).get('settled') for row in finished) and not wallet.get('active_settlement'):
            break
        assert time.monotonic() < deadline, 'actual proxy funding did not finish settlement'
        time.sleep(0.05)
    rows = list(db.usage_meter.find({'user_service_id': connection}))
    assert rows and all(row['billing_owner_id'] == owner and row['lago_metric_code'] == code for row in rows)
    assert any(row.get('funding', {}).get('credits_per_unit_pico') == 1000000 for row in rows)
    query['maximum_credits'] = '0.25'
    assert call('POST', '/api/v1/llm/credit-eligibility', query, key)['pricing_revision'] == first['pricing_revision']
    checks.append('actual model proxy uses the same personal payer, connection and exact price')
    # Confirm a genuinely empty wallet with no grants is refused before dispatch.
    db.billing_wallet.update_one({'owner_id': owner}, {'$set': {'balance_credits': Decimal128('0'), 'reserved_credits': Decimal128('0')}})
    empty_before = snapshot()
    empty = call('POST', '/api/v1/llm/credit-eligibility', query, key)
    assert empty['status'] == 'insufficient', empty
    assert snapshot() == empty_before
    calls_before = len(model_calls)
    call('POST', proxy, message, key, (402,))
    assert len(model_calls) == calls_before
    checks.append('confirmed empty-wallet result agrees with actual proxy refusal without model dispatch')
    # Request size, schema and caller authority through the actual HTTP route.
    db.billing_wallet.update_one({'owner_id': owner}, {'$set': {'balance_credits': Decimal128('10'), 'reserved_credits': Decimal128('0')}})
    query['maximum_credits'] = '0.25'
    before = snapshot()
    call('POST', '/api/v1/llm/credit-eligibility', {**query, 'padding': 'x' * 20000}, key, (413,))
    large_inner = json.dumps({**message, 'messages': [{'role': 'user', 'content': 'x' * 9000}]})
    call('POST', '/api/v1/llm/credit-eligibility', {**query, 'request_body': large_inner}, key, (400, 422))
    no_body = {k: v for k, v in query.items() if k != 'request_body'}
    count = len(provider_calls)
    unbounded = call('POST', '/api/v1/llm/credit-eligibility', no_body, key)
    assert (unbounded['status'], unbounded['reason']) == ('unsupported', 'request_bound_required')
    assert len(provider_calls) == count
    checks.append('route body limit rejects oversized JSON and missing request bounds read no provider')
    unicode_model = '界' * 256
    unicode_query = {**query, 'model': unicode_model, 'request_body': json.dumps({**message, 'model': unicode_model})}
    assert call('POST', '/api/v1/llm/credit-eligibility', unicode_query, key)['status'] == 'eligible'
    for invalid in ('界' * 257, 'model\u0085'):
        call('POST', '/api/v1/llm/credit-eligibility', {**query, 'model': invalid}, key, (400, 422))
    checks.append('model character limits accept 256 CJK codepoints and reject controls and excess')
    foreign = copy.deepcopy(db.user_services.find_one({'_id': connection}))
    foreign_id = str(uuid.uuid4())
    foreign.update(_id=foreign_id, user_id=str(uuid.uuid4()), slug='foreign-' + suffix)
    db.user_services.insert_one(foreign)
    count = len(provider_calls)
    call('POST', '/api/v1/llm/credit-eligibility', {**query, 'connection_id': foreign_id}, key, (404,))
    assert len(provider_calls) == count
    org = call('POST', '/api/v1/orgs', {'display_name': 'Eligibility org ' + suffix, 'slug': 'eligibility-org-' + suffix}, human, (200, 201))
    org_id = org.get('id', org.get('org_id'))
    assert org_id, org
    org_connection = call('POST', '/api/v1/keys', {'service_slug': slug, 'label': 'Org fixture',
                          'credential': secrets.token_urlsafe(24), 'target_org_id': org_id}, human, (200, 201))['id']
    count = len(provider_calls)
    org_read = call('POST', '/api/v1/llm/credit-eligibility', {**query, 'connection_id': org_connection}, human)
    assert org_read['status'] == 'unsupported' and len(provider_calls) == count
    db.user_services.delete_one({'_id': foreign_id})
    checks.append('foreign personal connections return 404 and authorized org routes are unsupported without provider reads')
    db.billing_wallet.update_one({'owner_id': owner}, {'$set': {'suspended': True}})
    suspended_before = snapshot()
    suspended = call('POST', '/api/v1/llm/credit-eligibility', query, key)
    assert (suspended['status'], suspended['reason']) == ('insufficient', 'wallet_suspended')
    assert snapshot() == suspended_before
    count = len(model_calls)
    call('POST', proxy, message, key, (402,))
    assert len(model_calls) == count
    db.billing_wallet.update_one({'owner_id': owner}, {'$set': {'suspended': False}})
    checks.append('suspended wallet is nonretryable and agrees with real proxy refusal')
    # A ceiling above the old one-token floor but below the default 4096-token
    # output reservation cannot be called eligible. Repeat for n > 1.
    for request, maximum in [(message, '0.0001'),
                              ({**message, 'max_tokens': 100, 'max_completion_tokens': 200, 'n': 3}, '0.0005')]:
        bounded_query = {**query, 'maximum_credits': maximum, 'request_body': json.dumps(request)}
        db.billing_wallet.update_one({'owner_id': owner}, {'$set': {'balance_credits': Decimal128(maximum), 'reserved_credits': Decimal128('0')}})
        bounded_before = snapshot()
        refused = call('POST', '/api/v1/llm/credit-eligibility', bounded_query, key)
        assert (refused['status'], refused['reason']) == ('unsupported', 'ceiling_below_admission_minimum'), refused
        assert snapshot() == bounded_before
        count = len(model_calls)
        call('POST', proxy, request, key, (402,))
        assert len(model_calls) == count
    checks.append('shared admission bound covers default output, explicit caps and n; real proxy refuses before dispatch')
    # Keep this sequence inside one fixed minute so the seventh call tests
    # the published credential limit, not the crossing of two windows.
    db.billing_wallet.update_one({'owner_id': owner}, {'$set': {'balance_credits': Decimal128('10'), 'reserved_credits': Decimal128('0')}})
    if time.time() % 60 > 50:
        time.sleep(61 - time.time() % 60)
    db.coordination_rate_windows.delete_many({'namespace': {'$in': ['model_credit_owner', 'model_credit_credential']}})
    reset_observation_limits = False
    limit_before = snapshot()
    for _ in range(6):
        assert call('POST', '/api/v1/llm/credit-eligibility', query, key)['status'] == 'eligible'
    count = len(provider_calls)
    call('POST', '/api/v1/llm/credit-eligibility', query, key, (429,))
    assert len(provider_calls) == count and snapshot() == limit_before
    reset_observation_limits = True
    checks.append('seventh credential query is rate limited without another provider read or financial write')
    print(json.dumps({'passed': len(checks), 'checks': checks, 'model_calls': len(model_calls)}, indent=2))
    provider.shutdown()
    downstream.shutdown()


if __name__ == '__main__':
    run()
