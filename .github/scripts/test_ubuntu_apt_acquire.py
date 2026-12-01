import shlex
import unittest
from pathlib import Path

import test_install_linux_build_deps as installer


HELPER = Path(__file__).with_name("ubuntu-apt-acquire.sh").resolve()


class AcquisitionFallbackTests(unittest.TestCase):
    # Reuse the network-free apt/sudo harness, not its wrapper-specific tests.
    setUp = installer.BuildDependencyTests.setUp
    invoke = installer.BuildDependencyTests.invoke

    def call(self, failure="", arch="amd64", script=HELPER, args=("--host", "libdbus-1-dev")):
        return self.invoke(failure, arch=arch, script=script, args=args)

    def attempts(self):
        return (self.root / "attempts").read_text().splitlines()

    def test_primary_update_failure_uses_isolated_signed_fallback(self):
        result = self.call("primary-update")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.attempts(), ["primary update", "fallback update", "fallback download", "fallback install"])
        sources = self.sources.read_text()
        self.assertEqual(sources.count("URIs: https://azure.archive.ubuntu.com/ubuntu\n"), 6)
        self.assertEqual(sources.count("Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n"), 8)
        self.assertEqual(sources.count("Suites: noble noble-updates noble-backports\n"), 4)
        self.assertEqual(sources.count("Suites: noble-security\n"), 4)
        arguments = self.arguments.read_text().splitlines()
        self.assertEqual(arguments.count("APT::Update::Error-Mode=any"), 4)
        lists = [a.split("=", 1)[1] for a in arguments if a.startswith("Dir::State::Lists=")]
        self.assertNotEqual(lists[0], lists[1])
        self.assertEqual(len(set(lists[1:])), 1)
        self.assertIn("satisfied by fallback (azure.archive.ubuntu.com)", result.stdout)
        for prohibited in ("--allow-unauthenticated", "AllowInsecureRepositories", "Check-Valid-Until=false", "--fix-missing"):
            self.assertNotIn(prohibited, self.arguments.read_text())

    def test_primary_package_download_failure_reacquires_before_install(self):
        result = self.call("primary-download")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.attempts(), ["primary update", "primary download", "fallback update", "fallback download", "fallback install"])
        self.assertEqual(self.arguments.read_text().splitlines().count("--download-only"), 2)
        self.assertEqual(self.arguments.read_text().splitlines().count("--no-download"), 1)

    def test_primary_timeout_leaves_budget_for_fallback(self):
        result = self.call("primary-timeout")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.root / "timeouts").read_text().splitlines(), ["60s", "120s"])
        self.assertEqual(self.attempts(), ["fallback update", "fallback download", "fallback install"])

    def test_both_update_failures_are_fatal_without_install(self):
        result = self.call("update")
        self.assertEqual(result.returncode, 17, result.stderr)
        self.assertEqual(self.attempts(), ["primary update", "fallback update"])

    def test_both_download_failures_are_fatal_without_install(self):
        result = self.call("download")
        self.assertEqual(result.returncode, 17, result.stderr)
        self.assertEqual(self.attempts(), ["primary update", "primary download", "fallback update", "fallback download"])

    def test_dpkg_failure_never_switches_source(self):
        result = self.call("install")
        self.assertEqual(result.returncode, 17, result.stderr)
        self.assertEqual(self.attempts(), ["primary update", "primary download", "primary install"])
        self.assertNotIn("azure.archive", self.sources.read_text())

    def test_ports_failure_never_uses_amd64_mirror(self):
        result = self.call("primary-update", arch="arm64")
        self.assertEqual(result.returncode, 17, result.stderr)
        self.assertEqual(self.attempts(), ["primary update"])
        self.assertIn("https://ports.ubuntu.com/ubuntu-ports", self.sources.read_text())
        self.assertNotIn("azure.archive", self.sources.read_text())

    def test_primary_success_is_reported_without_fallback(self):
        result = self.call()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Ubuntu acquisition satisfied by primary.", result.stdout)
        self.assertEqual((self.root / "timeouts").read_text().splitlines(), ["60s"])

    def test_actual_desktop_package_invocation_bootstraps_without_ca(self):
        # Exercise the Dockerfile's real argv under the no-CA filesystem state
        # of its minimal base image, without Docker/network or host apt changes.
        dockerfile = HELPER.parents[2] / "cli/Dockerfile.machine"
        desktop = dockerfile.read_text().split("FROM ubuntu:24.04 AS desktop", 1)[1]
        command = desktop.split("RUN bash /tmp/nyxid-ubuntu-apt-acquire.sh ", 1)[1].split(" && rm ", 1)[0]
        packages = tuple(shlex.split(command.replace("\\\n", " ")))
        helper = self.root / "desktop-acquire.sh"
        helper.write_text(HELPER.read_text().replace("/etc/ssl/certs/ca-certificates.crt", str(self.root / "missing-ca-bundle")))
        result = self.call("primary-download", script=helper, args=packages)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.attempts(), ["primary update", "primary download", "fallback update", "fallback download", "fallback install"])
        self.assertIn("http://azure.archive.ubuntu.com/ubuntu", self.sources.read_text())
        for package in ("ca-certificates", "chromium", "debian-archive-keyring"):
            if package == "chromium":
                self.assertNotIn(package, packages)  # Debian phase stays separate.
            else:
                self.assertIn(package, packages)
        self.assertIn("--no-install-recommends", packages)


if __name__ == "__main__":
    unittest.main()
