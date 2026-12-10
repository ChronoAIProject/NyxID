# SPDX-License-Identifier: AGPL-3.0-only
"""Explicit native bridge environment; no ambient provider/cloud/DB authority."""
ALLOWED = frozenset(("HOME", "USER", "LOGNAME", "TMPDIR", "PATH", "LANG"))
BRIDGE_KEYS = frozenset(("NYXID_COUNTRY_TAX_BRIDGE_FIXTURE", "NYXID_COUNTRY_TAX_BRIDGE_URL"))
FORBIDDEN_PREFIXES = ("STRIPE_", "LAGO_", "BILLING_", "AWS_", "AZURE_", "GOOGLE_", "GCP_", "DATABASE_", "NYXID_TEST_DATABASE")

def assert_minimal_environment(env):
    if set(env) - ALLOWED - BRIDGE_KEYS - {"RUST_MIN_STACK"}:
        raise ValueError("Unexpected native bridge environment key")
    if any(key.startswith(FORBIDDEN_PREFIXES) or "API_KEY" in key or "SECRET" in key for key in env):
        raise ValueError("Ambient provider/cloud/DB authority in native bridge environment")
    if int(env["RUST_MIN_STACK"]) < 8388608:
        raise ValueError("Native bridge stack is below its required minimum")

def native_environment(parent):
    env = {key: parent[key] for key in ALLOWED if key in parent}
    env["RUST_MIN_STACK"] = str(max(8388608, int(parent.get("RUST_MIN_STACK", "8388608"))))
    assert_minimal_environment(env)
    return env
