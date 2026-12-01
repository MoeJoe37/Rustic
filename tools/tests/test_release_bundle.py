"""Unit tests for tools/release_bundle.py (`release.artifacts`)."""

from __future__ import annotations

import json
from pathlib import Path
import sys
import tarfile
import tempfile
import tomllib
import unittest

TOOLS_DIR = Path(__file__).resolve().parents[1]
REPO_ROOT = TOOLS_DIR.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import release_bundle  # noqa: E402


class ReleaseBundleTest(unittest.TestCase):
    def _make_config(self, out_dir: Path, binary: Path | None = None) -> release_bundle.BundleConfig:
        return release_bundle.BundleConfig(
            repo_root=REPO_ROOT,
            output_dir=out_dir,
            version="0.2.0-beta.1",
            target="x86_64-unknown-linux-gnu",
            channel="beta",
            sequence=42,
            source_date_epoch=1735689600,
            expires_unix=1738281600,
            base_url="https://releases.rustic.example/beta",
            key_id="release-2026-q4",
            binary_path=binary,
            git_commit="0" * 40,
        )

    def test_reproducible_build_produces_bit_for_bit_identical_digests(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "rustic"
            fake_bin.write_bytes(b"\x7fELF-rustic-test-binary")
            cfg = self._make_config(Path(tmp) / "out", binary=fake_bin)
            ok, digests = release_bundle.check_reproducible(cfg)
            self.assertTrue(ok)
            self.assertIn("rustic-0.2.0-beta.1-x86_64-unknown-linux-gnu.tar.gz", digests)
            self.assertIn("sbom.cdx.json", digests)
            self.assertIn("THIRD_PARTY_NOTICES.txt", digests)
            self.assertIn("build-metadata.json", digests)
            self.assertIn("update-manifest.txt", digests)
            self.assertIn("SHA256SUMS", digests)

    def test_sbom_lists_every_cargo_lock_package_with_purl_and_checksum(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = self._make_config(Path(tmp))
            written = release_bundle.build_release_bundle(cfg)

            sbom = json.loads(written["sbom.cdx.json"].read_text(encoding="utf-8"))
            self.assertEqual(sbom["bomFormat"], "CycloneDX")
            self.assertEqual(sbom["specVersion"], "1.5")
            self.assertTrue(sbom["serialNumber"].startswith("urn:uuid:"))
            self.assertEqual(sbom["metadata"]["component"]["name"], "rustic")

            lock = tomllib.loads((REPO_ROOT / "Cargo.lock").read_text(encoding="utf-8"))
            lock_pkgs = lock["package"]
            self.assertEqual(len(sbom["components"]), len(lock_pkgs))

            by_purl = {c["purl"]: c for c in sbom["components"]}
            for pkg in lock_pkgs:
                purl = f"pkg:cargo/{pkg['name']}@{pkg['version']}"
                self.assertIn(purl, by_purl)
                if "checksum" in pkg:
                    hashes = by_purl[purl].get("hashes", [])
                    self.assertTrue(
                        any(h["alg"] == "SHA-256" and h["content"] == pkg["checksum"] for h in hashes)
                    )

    def test_archive_metadata_notices_and_update_manifest_contents(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "rustic"
            fake_bin.write_bytes(b"mock-binary-payload")
            cfg = self._make_config(Path(tmp) / "out", binary=fake_bin)
            written = release_bundle.build_release_bundle(cfg)

            archive_name = "rustic-0.2.0-beta.1-x86_64-unknown-linux-gnu.tar.gz"
            archive_path = written[archive_name]
            with tarfile.open(archive_path, "r:gz") as tf:
                members = tf.getmembers()
                names = [m.name for m in members]
                self.assertEqual(names, sorted(names))
                self.assertIn(f"rustic-0.2.0-beta.1-x86_64-unknown-linux-gnu/bin/rustic", names)
                self.assertIn(f"rustic-0.2.0-beta.1-x86_64-unknown-linux-gnu/sbom.cdx.json", names)
                self.assertIn(
                    f"rustic-0.2.0-beta.1-x86_64-unknown-linux-gnu/THIRD_PARTY_NOTICES.txt",
                    names,
                )
                self.assertIn(
                    f"rustic-0.2.0-beta.1-x86_64-unknown-linux-gnu/build-metadata.json",
                    names,
                )
                for member in members:
                    self.assertEqual(member.mtime, cfg.source_date_epoch)
                    self.assertEqual(member.uid, 0)
                    self.assertEqual(member.gid, 0)
                    self.assertEqual(member.uname, "")
                    self.assertEqual(member.gname, "")

            notices = written["THIRD_PARTY_NOTICES.txt"].read_text(encoding="utf-8")
            self.assertIn("Rustic Third-Party Software Notices", notices)
            # Repository ships third_party/licenses/*.txt files.
            self.assertIn("FILE:", notices)

            metadata = json.loads(written["build-metadata.json"].read_text(encoding="utf-8"))
            self.assertTrue(metadata["reproducible"])
            self.assertEqual(metadata["version"], "0.2.0-beta.1")
            self.assertEqual(metadata["target"], "x86_64-unknown-linux-gnu")
            self.assertEqual(metadata["source_date_epoch"], 1735689600)

            manifest_lines = dict(
                line.split("=", 1)
                for line in written["update-manifest.txt"].read_text(encoding="utf-8").splitlines()
            )
            self.assertEqual(manifest_lines["format_version"], "1")
            self.assertEqual(manifest_lines["version"], "0.2.0-beta.1")
            self.assertEqual(manifest_lines["sequence"], "42")
            self.assertEqual(manifest_lines["channel"], "beta")
            self.assertEqual(manifest_lines["target"], "x86_64-unknown-linux-gnu")
            self.assertEqual(
                manifest_lines["artifact_sha256"],
                release_bundle.sha256_file(archive_path),
            )
            self.assertEqual(
                int(manifest_lines["artifact_bytes"]),
                archive_path.stat().st_size,
            )
            self.assertTrue(manifest_lines["artifact_url"].startswith("https://"))
            self.assertTrue(manifest_lines["release_notes_url"].startswith("https://"))

            unsigned = release_bundle.unsigned_manifest_payload(manifest_lines)
            self.assertTrue(unsigned.startswith(b"rustic-update-v1\n"))

            sha_sums = written["SHA256SUMS"].read_text(encoding="utf-8")
            self.assertIn(f"{release_bundle.sha256_file(archive_path)}  {archive_name}", sha_sums)

    def test_rejects_non_https_urls_and_invalid_signature_hex(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = release_bundle.BundleConfig(
                repo_root=REPO_ROOT,
                output_dir=Path(tmp),
                version="0.2.0",
                target="x86_64-unknown-linux-gnu",
                base_url="http://insecure.example",
            )
            with self.assertRaises(ValueError):
                release_bundle.build_release_bundle(cfg)

            bad_sig = release_bundle.BundleConfig(
                repo_root=REPO_ROOT,
                output_dir=Path(tmp),
                version="0.2.0",
                target="x86_64-unknown-linux-gnu",
                signature_hex="abcd",
            )
            with self.assertRaises(ValueError):
                release_bundle.build_release_bundle(bad_sig)


if __name__ == "__main__":
    unittest.main()
