from concurrent.futures import ThreadPoolExecutor
import hashlib
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch
import venv

import install_stage


class ManagedInstallTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory(prefix="mesh stage ")
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.managed = self.home / "managed"
        self.provision = Mock(side_effect=self.write_model)
        self.probe = Mock()
        self.disk_usage = Mock(return_value=Mock(free=install_stage.MIN_FREE_BYTES))
        model = b"test weights"
        self.artifacts = {"model.safetensors": model, "config.json": b"{}"}
        pins = {name: hashlib.sha256(data).hexdigest() for name, data in self.artifacts.items()}
        patcher = patch.object(install_stage, "EXPECTED_FILE_HASHES", pins)
        patcher.start()
        self.addCleanup(patcher.stop)

    def write_model(self, version):
        model = version / "model"
        model.mkdir()
        for name, data in self.artifacts.items():
            (model / name).write_bytes(data)

    def install(self):
        return install_stage.install(self.home, provision_version=self.provision,
                                     probe=self.probe, disk_usage=self.disk_usage)

    def test_good_install_keeps_real_venv_at_its_original_path(self):
        def build(version):
            self.write_model(version)
            env = version / "venv"
            venv.EnvBuilder(with_pip=False).create(env)
            # distlib uses a shell trampoline for console entry points in paths with spaces.
            console = env / "bin/stage-test"
            console.write_text(
                f'#!/bin/sh\nexec "{env}/bin/python" -c \'import sys; print(sys.prefix)\'\n'
            )
            console.chmod(0o700)

        self.provision.side_effect = build
        version = self.install()
        self.assertEqual(install_stage.active_version(self.managed), version)
        self.probe.assert_called_once_with(version)
        active_bin = self.managed / "current/venv/bin"
        output = subprocess.check_output(
            ["sh", "-c", '. "$1/activate" && command -v python && stage-test', "sh", active_bin],
            text=True,
        )
        self.assertEqual(output.splitlines(), [str(version / "venv/bin/python"), str(version / "venv")])

    def test_existing_good_install_skips_download_and_disk_check(self):
        version = self.install()
        self.disk_usage.reset_mock()
        self.assertEqual(self.install(), version)
        self.provision.assert_called_once_with(version)
        self.disk_usage.assert_not_called()

    def test_interrupted_replacement_preserves_active_version_and_can_retry(self):
        previous = self.install()
        self.probe.side_effect = install_stage.InstallError("runtime needs repair")
        self.provision.side_effect = KeyboardInterrupt
        with self.assertRaises(KeyboardInterrupt):
            self.install()
        self.assertEqual(install_stage.active_version(self.managed), previous)
        self.assertEqual(list(self.managed.glob("version-*")), [previous])
        self.provision.side_effect = self.write_model
        self.probe.side_effect = [install_stage.InstallError("runtime needs repair"), None]
        replacement = self.install()
        self.assertNotEqual(replacement, previous)
        self.assertEqual(install_stage.active_version(self.managed), replacement)
        install_stage.verify_model(previous / "model")

    def test_concurrent_installs_reuse_one_published_version(self):
        with ThreadPoolExecutor(max_workers=2) as pool:
            first = pool.submit(self.install)
            second = pool.submit(self.install)
            version = first.result()
            self.assertEqual(second.result(), version)
        self.provision.assert_called_once_with(version)
        self.assertEqual(install_stage.active_version(self.managed), version)

    def test_failed_first_install_can_retry(self):
        self.provision.side_effect = install_stage.InstallError("dependency installation failed")
        with self.assertRaisesRegex(install_stage.InstallError, "dependency installation failed"):
            self.install()
        self.assertIsNone(install_stage.active_version(self.managed))
        self.provision.side_effect = self.write_model
        self.assertEqual(self.install(), install_stage.active_version(self.managed))

    def test_insufficient_space_fails_before_provisioning(self):
        self.disk_usage.return_value.free = install_stage.MIN_FREE_BYTES - 1
        with self.assertRaisesRegex(install_stage.InstallError, "2 GiB of free disk space"):
            self.install()
        self.provision.assert_not_called()

    def test_wrong_artifact_is_never_published(self):
        self.artifacts["model.safetensors"] = b"wrong weights"
        with self.assertRaisesRegex(install_stage.InstallError, "hash mismatch: model.safetensors"):
            self.install()
        self.probe.assert_not_called()
        self.assertIsNone(install_stage.active_version(self.managed))
        self.assertEqual(list(self.managed.glob("version-*")), [])


if __name__ == "__main__":
    unittest.main()
