#!/usr/bin/env python3
"""Synthetic release-gate fixtures; never contact GitHub or sign artifacts."""
import base64
import importlib.util
from pathlib import Path
import unittest


MODULE = Path(__file__).with_name("verify_release_metadata.py")
spec = importlib.util.spec_from_file_location("verify_release_metadata", MODULE)
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class ReleaseMetadataTests(unittest.TestCase):
    def setUp(self):
        self.signature = base64.b64encode(b"untrusted comment: synthetic\n" + b"A" * 160).decode()
        self.release = {
            "isDraft": True,
            "assets": [{"name": name} for name in (
                "latest.json", "Permagent_1.32.0_aarch64.app.tar.gz", "Permagent_1.32.0_aarch64.app.tar.gz.sig",
                "Permagent_1.32.0_aarch64.dmg",
            )],
        }
        self.manifest = {
            "version": "1.32.0",
            "platforms": {"darwin-aarch64": {
                "url": "https://github.com/example/repo/releases/download/v1.32.0/Permagent_1.32.0_aarch64.app.tar.gz",
                "signature": self.signature,
            }},
        }

    def errors(self):
        return gate.validate(self.release, self.manifest, self.signature,
                             tag="v1.32.0", version="1.32.0",
                             repository="example/repo", platform="darwin-aarch64")

    def test_accepts_complete_signed_draft_metadata(self):
        self.assertEqual(self.errors(), [])

    def test_rejects_public_release_before_final_gate(self):
        self.release["isDraft"] = False
        self.assertIn("release is not a draft", self.errors())

    def test_rejects_missing_detached_signature_asset(self):
        self.release["assets"] = [a for a in self.release["assets"] if a["name"] != "Permagent_1.32.0_aarch64.app.tar.gz.sig"]
        self.assertIn("release asset missing: Permagent_1.32.0_aarch64.app.tar.gz.sig", self.errors())

    def test_rejects_wrong_version_and_platform(self):
        self.manifest["version"] = "1.31.0"
        self.manifest["platforms"] = {}
        errors = self.errors()
        self.assertIn("latest.json version does not match the release tag", errors)
        self.assertIn("latest.json has no darwin-aarch64 platform entry", errors)

    def test_rejects_a_different_repository_with_a_matching_asset_name(self):
        platform = self.manifest["platforms"]["darwin-aarch64"]
        platform["url"] = platform["url"].replace("example/repo", "another/repository")
        self.assertIn("updater URL does not point to this tag's signed archive", self.errors())

    def test_rejects_signature_mismatch_and_non_release_url(self):
        self.manifest["platforms"]["darwin-aarch64"]["signature"] = "B" * 160
        self.manifest["platforms"]["darwin-aarch64"]["url"] = "https://example.invalid/latest/Permagent_1.32.0_aarch64.app.tar.gz"
        errors = self.errors()
        self.assertIn("updater URL does not point to this tag's signed archive", errors)
        self.assertIn("latest.json signature does not match the uploaded .sig file", errors)


if __name__ == "__main__":
    unittest.main()
