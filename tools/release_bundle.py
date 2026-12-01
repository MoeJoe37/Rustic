#!/usr/bin/env python3
"""Reproducible desktop release packager, CycloneDX 1.5 SBOM generator, and
update-manifest emitter for Rustic (`release.artifacts`).

Pure Python 3.11+ standard library; no third-party packages required.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import uuid


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_SOURCE_DATE_EPOCH = 1700000000
UPDATE_MANIFEST_FORMAT_VERSION = 1
UPDATE_SIGNATURE_DOMAIN = b"rustic-update-v1\n"
VALID_CHANNELS = ("stable", "beta", "nightly")
CYCLONEDX_NAMESPACE = uuid.UUID("6f9619ff-8b86-d011-b42d-00cf4fc964ff")


@dataclass(frozen=True)
class BundleConfig:
    """Parameters controlling a deterministic release bundle build."""

    repo_root: Path
    output_dir: Path
    version: str
    target: str
    channel: str = "beta"
    sequence: int = 1
    source_date_epoch: int = DEFAULT_SOURCE_DATE_EPOCH
    expires_unix: int = DEFAULT_SOURCE_DATE_EPOCH + 30 * 86400
    base_url: str = "https://releases.rustic.example"
    release_notes_url: str | None = None
    key_id: str = "release-key-unassigned"
    signature_hex: str = "0" * 128
    binary_path: Path | None = None
    rust_version: str | None = None
    git_commit: str | None = None


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while chunk := fh.read(65536):
            h.update(chunk)
    return h.hexdigest()


def read_workspace_metadata(repo_root: Path) -> dict[str, str]:
    """Read workspace package version, rust-version, and license from Cargo.toml."""
    cargo_toml = tomllib.loads((repo_root / "Cargo.toml").read_text(encoding="utf-8"))
    pkg = cargo_toml.get("workspace", {}).get("package", {})
    return {
        "version": str(pkg.get("version", "0.1.0")),
        "rust_version": str(pkg.get("rust-version", "1.85")),
        "license": str(pkg.get("license", "AGPL-3.0-only")),
        "repository": str(pkg.get("repository", "")),
    }


def detect_git_commit(repo_root: Path) -> str:
    """Return the current HEAD commit SHA, or 'unknown' if git is unavailable."""
    try:
        out = subprocess.check_output(
            ["git", "rev-parse", "HEAD"],
            cwd=repo_root,
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
        return out if out else "unknown"
    except (OSError, subprocess.SubprocessError):
        return "unknown"


def parse_cargo_lock(lock_path: Path) -> list[dict[str, object]]:
    """Parse Cargo.lock into deterministically sorted package records."""
    raw = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    packages = raw.get("package", [])
    records: list[dict[str, object]] = []
    for pkg in packages:
        name = str(pkg["name"])
        version = str(pkg["version"])
        source = pkg.get("source")
        checksum = pkg.get("checksum")
        records.append(
            {
                "name": name,
                "version": version,
                "source": str(source) if source is not None else "workspace",
                "checksum": str(checksum) if checksum is not None else None,
            }
        )
    records.sort(key=lambda r: (str(r["name"]), str(r["version"]), str(r["source"])))
    return records


def generate_cyclonedx_sbom(
    *,
    repo_root: Path,
    version: str,
    target: str,
    source_date_epoch: int,
    workspace_meta: dict[str, str],
) -> dict[str, object]:
    """Build a deterministic CycloneDX 1.5 JSON SBOM from Cargo.lock."""
    lock_path = repo_root / "Cargo.lock"
    lock_sha256 = sha256_file(lock_path)
    packages = parse_cargo_lock(lock_path)

    timestamp = (
        datetime.fromtimestamp(source_date_epoch, tz=timezone.utc)
        .strftime("%Y-%m-%dT%H:%M:%SZ")
    )
    serial_seed = f"rustic:{version}:{target}:{lock_sha256}"
    serial_number = f"urn:uuid:{uuid.uuid5(CYCLONEDX_NAMESPACE, serial_seed)}"

    components: list[dict[str, object]] = []
    for pkg in packages:
        name = str(pkg["name"])
        pkg_version = str(pkg["version"])
        source = str(pkg["source"])
        checksum = pkg["checksum"]
        purl = f"pkg:cargo/{name}@{pkg_version}"
        comp: dict[str, object] = {
            "type": "library",
            "bom-ref": purl,
            "name": name,
            "version": pkg_version,
            "purl": purl,
            "scope": "required",
            "properties": [
                {"name": "rustic:source", "value": source},
            ],
        }
        if isinstance(checksum, str) and checksum:
            comp["hashes"] = [{"alg": "SHA-256", "content": checksum}]
        components.append(comp)

    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": serial_number,
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "tools": [
                {
                    "vendor": "Rustic",
                    "name": "tools/release_bundle.py",
                    "version": version,
                }
            ],
            "component": {
                "type": "application",
                "bom-ref": f"pkg:generic/rustic@{version}?target={target}",
                "name": "rustic",
                "version": version,
                "licenses": [{"license": {"id": workspace_meta["license"]}}],
                "properties": [
                    {"name": "rustic:target", "value": target},
                    {"name": "rustic:cargo-lock-sha256", "value": lock_sha256},
                ],
            },
        },
        "components": components,
    }


def aggregate_third_party_notices(repo_root: Path) -> bytes:
    """Aggregate all license texts in third_party/licenses/ deterministically."""
    licenses_dir = repo_root / "third_party" / "licenses"
    lines: list[str] = [
        "Rustic Third-Party Software Notices",
        "===================================",
        "",
        "This file is deterministically generated from third_party/licenses/.",
        "",
    ]
    if licenses_dir.is_dir():
        files = sorted(
            (p for p in licenses_dir.iterdir() if p.is_file()),
            key=lambda p: p.name,
        )
        for path in files:
            content = path.read_text(encoding="utf-8", errors="replace")
            normalized = content.replace("\r\n", "\n").replace("\r", "\n").rstrip("\n")
            lines.append("=" * 72)
            lines.append(f"FILE: {path.name}")
            lines.append("=" * 72)
            lines.append(normalized)
            lines.append("")
    return ("\n".join(lines) + "\n").encode("utf-8")


def build_metadata_json(
    *,
    config: BundleConfig,
    workspace_meta: dict[str, str],
    component_count: int,
    cargo_lock_sha256: str,
) -> bytes:
    """Serialize deterministic build-metadata.json."""
    payload = {
        "version": config.version,
        "target": config.target,
        "channel": config.channel,
        "sequence": config.sequence,
        "source_date_epoch": config.source_date_epoch,
        "rust_version": config.rust_version or workspace_meta["rust_version"],
        "git_commit": config.git_commit or detect_git_commit(config.repo_root),
        "license": workspace_meta["license"],
        "cargo_lock_sha256": cargo_lock_sha256,
        "sbom_component_count": component_count,
        "reproducible": True,
    }
    return (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")


def create_reproducible_tar_gz(
    entries: list[tuple[str, bytes, int]],
    source_date_epoch: int,
) -> bytes:
    """Create a bit-for-bit reproducible .tar.gz archive from (arcname, data, mode)."""
    tar_buffer = io.BytesIO()
    with tarfile.open(
        fileobj=tar_buffer,
        mode="w",
        format=tarfile.GNU_FORMAT,
    ) as tf:
        for arcname, data, mode in sorted(entries, key=lambda item: item[0]):
            info = tarfile.TarInfo(name=arcname)
            info.size = len(data)
            info.mtime = source_date_epoch
            info.mode = mode
            info.uid = 0
            info.gid = 0
            info.uname = ""
            info.gname = ""
            tf.addfile(info, io.BytesIO(data))

    gz_buffer = io.BytesIO()
    with gzip.GzipFile(
        filename="",
        mode="wb",
        fileobj=gz_buffer,
        compresslevel=9,
        mtime=0,
    ) as gz:
        gz.write(tar_buffer.getvalue())
    return gz_buffer.getvalue()


def unsigned_manifest_payload(fields: dict[str, str]) -> bytes:
    """Return the exact domain-separated bytes verified by crates/rustic-cli/src/updates.rs."""
    body = (
        f"format_version={fields['format_version']}\n"
        f"version={fields['version']}\n"
        f"sequence={fields['sequence']}\n"
        f"channel={fields['channel']}\n"
        f"target={fields['target']}\n"
        f"artifact_url={fields['artifact_url']}\n"
        f"artifact_sha256={fields['artifact_sha256']}\n"
        f"artifact_bytes={fields['artifact_bytes']}\n"
        f"expires_unix={fields['expires_unix']}\n"
        f"release_notes_url={fields['release_notes_url']}\n"
        f"key_id={fields['key_id']}\n"
    )
    return UPDATE_SIGNATURE_DOMAIN + body.encode("utf-8")


def render_update_manifest(
    *,
    config: BundleConfig,
    archive_name: str,
    archive_sha256: str,
    archive_bytes: int,
) -> bytes:
    """Render update-manifest.txt in canonical format for crates/rustic-cli/src/updates.rs."""
    if config.channel not in VALID_CHANNELS:
        raise ValueError(f"unsupported channel: {config.channel!r}")
    base_url = config.base_url.rstrip("/")
    if not base_url.startswith("https://"):
        raise ValueError("base_url must use https://")
    notes_url = (
        config.release_notes_url
        if config.release_notes_url is not None
        else f"{base_url}/notes/{config.version}"
    )
    if not notes_url.startswith("https://"):
        raise ValueError("release_notes_url must use https://")
    if len(config.signature_hex) != 128 or any(
        ch not in "0123456789abcdefABCDEF" for ch in config.signature_hex
    ):
        raise ValueError("signature_hex must be 128 hexadecimal characters")

    text = (
        f"format_version={UPDATE_MANIFEST_FORMAT_VERSION}\n"
        f"version={config.version}\n"
        f"sequence={config.sequence}\n"
        f"channel={config.channel}\n"
        f"target={config.target}\n"
        f"artifact_url={base_url}/{archive_name}\n"
        f"artifact_sha256={archive_sha256}\n"
        f"artifact_bytes={archive_bytes}\n"
        f"expires_unix={config.expires_unix}\n"
        f"release_notes_url={notes_url}\n"
        f"key_id={config.key_id}\n"
        f"signature_hex={config.signature_hex.lower()}\n"
    )
    return text.encode("utf-8")


def build_release_bundle(config: BundleConfig) -> dict[str, Path]:
    """Build all deterministic release artifacts into config.output_dir."""
    config.output_dir.mkdir(parents=True, exist_ok=True)
    workspace_meta = read_workspace_metadata(config.repo_root)
    cargo_lock_sha256 = sha256_file(config.repo_root / "Cargo.lock")

    sbom = generate_cyclonedx_sbom(
        repo_root=config.repo_root,
        version=config.version,
        target=config.target,
        source_date_epoch=config.source_date_epoch,
        workspace_meta=workspace_meta,
    )
    sbom_bytes = (json.dumps(sbom, indent=2, sort_keys=True) + "\n").encode("utf-8")
    notices_bytes = aggregate_third_party_notices(config.repo_root)
    metadata_bytes = build_metadata_json(
        config=config,
        workspace_meta=workspace_meta,
        component_count=len(sbom["components"]),  # type: ignore[arg-type]
        cargo_lock_sha256=cargo_lock_sha256,
    )

    prefix = f"rustic-{config.version}-{config.target}"
    entries: list[tuple[str, bytes, int]] = [
        (f"{prefix}/sbom.cdx.json", sbom_bytes, 0o644),
        (f"{prefix}/THIRD_PARTY_NOTICES.txt", notices_bytes, 0o644),
        (f"{prefix}/build-metadata.json", metadata_bytes, 0o644),
    ]
    license_path = config.repo_root / "LICENSE"
    if license_path.is_file():
        entries.append((f"{prefix}/LICENSE", license_path.read_bytes(), 0o644))
    if config.binary_path is not None:
        bin_name = config.binary_path.name
        entries.append((f"{prefix}/bin/{bin_name}", config.binary_path.read_bytes(), 0o755))

    archive_name = f"{prefix}.tar.gz"
    archive_bytes = create_reproducible_tar_gz(entries, config.source_date_epoch)
    archive_sha256 = sha256_bytes(archive_bytes)

    manifest_bytes = render_update_manifest(
        config=config,
        archive_name=archive_name,
        archive_sha256=archive_sha256,
        archive_bytes=len(archive_bytes),
    )

    outputs: dict[str, bytes] = {
        archive_name: archive_bytes,
        "sbom.cdx.json": sbom_bytes,
        "THIRD_PARTY_NOTICES.txt": notices_bytes,
        "build-metadata.json": metadata_bytes,
        "update-manifest.txt": manifest_bytes,
    }

    sha_lines = [
        f"{sha256_bytes(data)}  {name}"
        for name, data in sorted(outputs.items(), key=lambda item: item[0])
    ]
    outputs["SHA256SUMS"] = ("\n".join(sha_lines) + "\n").encode("utf-8")

    written: dict[str, Path] = {}
    for name, data in outputs.items():
        path = config.output_dir / name
        path.write_bytes(data)
        written[name] = path
    return written


def check_reproducible(config: BundleConfig) -> tuple[bool, dict[str, str]]:
    """Build twice into isolated temp directories and verify identical SHA-256 digests."""
    with tempfile.TemporaryDirectory(prefix="rustic-repro-a-") as dir_a, tempfile.TemporaryDirectory(
        prefix="rustic-repro-b-"
    ) as dir_b:
        cfg_a = BundleConfig(**{**config.__dict__, "output_dir": Path(dir_a)})
        cfg_b = BundleConfig(**{**config.__dict__, "output_dir": Path(dir_b)})
        out_a = build_release_bundle(cfg_a)
        out_b = build_release_bundle(cfg_b)

        if set(out_a.keys()) != set(out_b.keys()):
            return False, {}
        digests: dict[str, str] = {}
        for name in sorted(out_a.keys()):
            sha_a = sha256_file(out_a[name])
            sha_b = sha256_file(out_b[name])
            if sha_a != sha_b:
                return False, {}
            digests[name] = sha_a
        return True, digests


def main(argv: list[str] | None = None) -> int:
    meta = read_workspace_metadata(ROOT)
    default_epoch = int(os.environ.get("SOURCE_DATE_EPOCH", str(DEFAULT_SOURCE_DATE_EPOCH)))

    parser = argparse.ArgumentParser(
        description="Build reproducible Rustic release archive, CycloneDX 1.5 SBOM, and update manifest."
    )
    parser.add_argument("--repo-root", type=Path, default=ROOT)
    parser.add_argument("--output-dir", type=Path, default=ROOT / "artifacts" / "release")
    parser.add_argument("--version", default=meta["version"])
    parser.add_argument("--target", default="x86_64-unknown-linux-gnu")
    parser.add_argument("--channel", choices=VALID_CHANNELS, default="beta")
    parser.add_argument("--sequence", type=int, default=1)
    parser.add_argument("--source-date-epoch", type=int, default=default_epoch)
    parser.add_argument("--expires-unix", type=int, default=None)
    parser.add_argument("--base-url", default="https://releases.rustic.example")
    parser.add_argument("--release-notes-url", default=None)
    parser.add_argument("--key-id", default="release-key-unassigned")
    parser.add_argument("--signature-hex", default="0" * 128)
    parser.add_argument("--binary", type=Path, default=None)
    parser.add_argument("--git-commit", default=None)
    parser.add_argument("--rust-version", default=None)
    parser.add_argument(
        "--check-reproducible",
        action="store_true",
        help="Build twice into temp dirs and assert bit-for-bit identical SHA-256 digests.",
    )
    args = parser.parse_args(argv)

    expires_unix = (
        args.expires_unix
        if args.expires_unix is not None
        else args.source_date_epoch + 30 * 86400
    )
    config = BundleConfig(
        repo_root=args.repo_root.resolve(),
        output_dir=args.output_dir.resolve(),
        version=args.version,
        target=args.target,
        channel=args.channel,
        sequence=args.sequence,
        source_date_epoch=args.source_date_epoch,
        expires_unix=expires_unix,
        base_url=args.base_url,
        release_notes_url=args.release_notes_url,
        key_id=args.key_id,
        signature_hex=args.signature_hex,
        binary_path=args.binary.resolve() if args.binary else None,
        rust_version=args.rust_version,
        git_commit=args.git_commit,
    )

    if args.check_reproducible:
        ok, digests = check_reproducible(config)
        if not ok:
            print("ERROR: release bundle build is NOT reproducible!", file=sys.stderr)
            return 1
        for name, digest in sorted(digests.items()):
            print(f"{digest}  {name}")
        print("OK: release bundle is bit-for-bit reproducible.")
        return 0

    written = build_release_bundle(config)
    for name, path in sorted(written.items()):
        print(f"{sha256_file(path)}  {path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
