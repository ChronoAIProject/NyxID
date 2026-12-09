# SPDX-License-Identifier: AGPL-3.0-only
import unittest
from bridge_environment import native_environment, assert_minimal_environment

class BridgeEnvironmentTests(unittest.TestCase):
    def test_ambient_authority_is_not_inherited(self):
        ambient = {key: "sensitive-marker" for key in (
            "STRIPE_SECRET_KEY", "LAGO_API_KEY", "BILLING_STRIPE_PURCHASE_KEY", "AWS_SECRET_ACCESS_KEY",
            "AZURE_CLIENT_SECRET", "GOOGLE_APPLICATION_CREDENTIALS", "GCP_TOKEN", "DATABASE_URL",
            "NYXID_TEST_DATABASE_URL", "API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "NYXID_COUNTRY_TAX_BRIDGE_FIXTURE", "NYXID_COUNTRY_TAX_BRIDGE_URL")}
        ambient.update(PATH="/installed/toolchain:/preserved/path", HOME="/synthetic/home", LANG="en_US.UTF-8", RUST_MIN_STACK="1")
        env=native_environment(ambient)
        self.assertEqual(env, {"PATH":ambient["PATH"],"HOME":ambient["HOME"],"LANG":ambient["LANG"],"RUST_MIN_STACK":"8388608"})
        self.assertNotIn("sensitive-marker",env.values())
    def test_extra_secret_or_database_key_is_rejected(self):
        for key in ("STRIPE_API_KEY","LAGO_API_KEY","AWS_PROFILE","DATABASE_URL","UNEXPECTED_FLAG"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                assert_minimal_environment({"RUST_MIN_STACK":"8388608",key:"must-not-reach-child"})
    def test_only_controlled_bridge_bindings_can_be_added(self):
        env=native_environment({"RUST_MIN_STACK":"16777216"})
        env.update(NYXID_COUNTRY_TAX_BRIDGE_FIXTURE="/private/fixture.json",NYXID_COUNTRY_TAX_BRIDGE_URL="http://127.0.0.1:12345")
        assert_minimal_environment(env)
        self.assertEqual(env["RUST_MIN_STACK"],"16777216")

if __name__ == "__main__":
    unittest.main()
