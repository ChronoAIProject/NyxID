#!/usr/bin/env python3
"""Adversarial deployment-input checks; HTTP/browser tests live in e2e-production."""
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("policy", Path(__file__).with_name("render-nginx.py"))
policy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(policy)


class PolicyInputs(unittest.TestCase):
    def test_origin_injection_and_ambiguous_urls_rejected(self):
        invalid = ["", "https://good.example; script-src *", "https://good.example\nadd_header X p;",
                   'https://good.example"', "https://good.example/path", "https://good.example?x=1",
                   "https://good.example#x", "https://user:password@good.example", "javascript:alert(1)",
                   "https://good.example\\@evil.example", "https://good.example:65536", "https://-bad.example",
                   "https://good.example:abc", "https://good.example:", "https://*.example", "https://good.example/$host"]
        for value in invalid:
            with self.subTest(value=value), self.assertRaises(ValueError):
                policy.origin(value, "test")

    def test_origin_canonicalization_and_ipv6(self):
        for source, expected in [("https://AUTH.example:443/", "https://auth.example"),
                                 ("http://[::1]:18089", "http://[::1]:18089"),
                                 ("https://auth.example:8443", "https://auth.example:8443")]:
            self.assertEqual(policy.origin(source, "test"), expected)

    def test_each_deployment_field_is_validated(self):
        for field in ["BACKEND_URL", "NYXID_PUBLIC_ORIGIN", "NYXID_BROWSER_CONNECT_ORIGINS"]:
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.render({field: 'https://example.com"; add_header X injected;'})
        with self.assertRaises(ValueError):
            self.render({"NYXID_BROWSER_CONNECT_ORIGINS": " ".join(["https://example.com"] * 17)})

    def test_split_origin_websockets_and_response_specific_policies(self):
        files = self.render({"NYXID_PUBLIC_ORIGIN": "https://app.example",
                             "NYXID_BROWSER_CONNECT_ORIGINS": "https://api.example:8443"})
        spa, proxy = files["spa-headers.conf"], files["proxy-headers.conf"]
        self.assertIn("wss://api.example:8443", spa)
        self.assertIn("https://api.example:8443", spa)
        self.assertIn("microphone=(self)", spa)
        self.assertNotIn("'unsafe-inline'", spa.split("script-src ", 1)[1].split(";", 1)[0])
        script_src = spa.split("script-src ", 1)[1].split(";", 1)[0]
        self.assertNotIn("'wasm-unsafe-eval'", script_src.split())
        worker = files["rive-worker-headers.conf"]
        self.assertIn("script-src 'self' 'wasm-unsafe-eval'", worker)
        self.assertIn("worker-src 'none'", worker)
        self.assertNotIn("'unsafe-eval'", worker)
        self.assertIn("rive-motion\\.worker-", files["default.conf"])
        self.assertNotIn("'unsafe-eval'", spa.split())
        self.assertNotIn("'unsafe-eval'", spa)
        self.assertIn("$nyxid_proxy_csp", proxy)
        self.assertNotIn("script-src", proxy)
        self.assertIn('Strict-Transport-Security "max-age=31536000"', spa)
        self.assertNotIn("includeSubDomains", spa)
        self.assertNotIn("preload", spa)
        self.assertIn('Strict-Transport-Security ""', self.render({})["spa-headers.conf"])

    def test_default_connect_sources_exclude_browser_analytics_vendors(self):
        spa = self.render({})["spa-headers.conf"]
        connect = spa.split("connect-src ", 1)[1].split('"', 1)[0].split()
        self.assertEqual(set(connect), {
            "'self'", "http://localhost:8080", "ws://localhost:8080",
            "https://api.telegram.org", "https://aevatar-console-backend-api.aevatar.ai",
            "https://www.facebook.com", "https://connect.facebook.net", "https://graph.facebook.com",
            "https://assets.unicorn.studio", "https://storage.googleapis.com/unicornstudio-production/",
            "https://oauth.telegram.org",
        })

    def test_generated_public_locations_use_complete_policy_at_custom_output(self):
        template = Path(__file__).parents[1].joinpath("nginx.conf.template").read_text()
        files = policy.render({}, template, Path("/tmp/custom-policy"), Path("/tmp/custom-dist"),
                              Path("/tmp/custom-dist/legal-cache.conf"),
                              public_routing="location = /security { include @@STATIC_HEADERS@@; }")
        self.assertIn(f'include "{Path("/tmp/custom-policy/spa-headers.conf").resolve()}";', files["public-routing.conf"])
        self.assertIn(f'include "{Path("/tmp/custom-policy/public-routing.conf").resolve()}";', files["default.conf"])
        self.assertIn(f'include "{Path("/tmp/custom-dist/public-routing-maps.conf").resolve()}";', files["default.conf"])
        self.assertNotIn("@@", "".join(files.values()))
        self.assertNotIn("$nyxid_referrer_policy", "".join(files.values()))
        self.assertNotIn("location = /privacy", files["default.conf"])

    def test_public_hit_format_requires_explicit_opt_in(self):
        for env in ({}, {"NYXID_PUBLIC_PAGE_HITS": "false"}, {"NYXID_PUBLIC_PAGE_HITS": "true; injected"}):
            config = self.render(env)["default.conf"]
            self.assertIn("access_log /var/log/nginx/access.log nyxid_frontend;", config)
            self.assertNotIn("access_log /var/log/nginx/access.log nyxid_public_page_hit", config)
        config = self.render({"NYXID_PUBLIC_PAGE_HITS": "true"})["default.conf"]
        self.assertIn("access_log /var/log/nginx/access.log nyxid_frontend if=$nyxid_operational_log;", config)
        self.assertIn("access_log /var/log/nginx/access.log nyxid_public_page_hit if=$nyxid_public_page_hit;", config)

    def test_export_preserves_length_and_propagates_abort(self):
        config = self.render({})["default.conf"]
        location = config.split("location = /api/v1/users/me/export {", 1)[1].split("}", 1)[0]
        self.assertIn("gzip off;", location)
        self.assertIn("proxy_buffering off;", location)
        self.assertIn("proxy_pass http://backend:3001;", location)
        self.assertIn("proxy_set_header Host $http_host;", location)
        self.assertIn("proxy_set_header X-Forwarded-Host $http_host;", location)

    def test_connector_continuation_ids_are_redacted(self):
        config = self.render({})["default.conf"]
        self.assertIn("~*^/connector-continuation(?:/|$) /connector-continuation/:id;", config)
        self.assertIn("~*^/api/v1/providers/callback/continuation/ /api/v1/providers/callback/continuation/:id;", config)

    @staticmethod
    def render(env):
        template = Path(__file__).parents[1].joinpath("nginx.conf.template").read_text()
        return policy.render(env, template, Path("/tmp/nyxid-policy"), Path("/tmp/dist"), Path("/tmp/legal-cache.conf"))


if __name__ == "__main__":
    unittest.main()
