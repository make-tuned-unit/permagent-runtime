#!/usr/bin/env python3
"""Validate the draft updater manifest against its release assets."""
import argparse
import json
from pathlib import Path


def validate(release, manifest, signature_text, *, tag, version, repository, platform):
    archive = f"Permagent_{version}_aarch64.app.tar.gz"
    errors = []
    if release.get("isDraft") is not True:
        errors.append("release is not a draft")
    assets = release.get("assets")
    names = {row.get("name") for row in assets or [] if isinstance(row, dict)}
    for name in ("latest.json", archive, archive + ".sig"):
        if name not in names:
            errors.append(f"release asset missing: {name}")
    if f"Permagent_{version}_aarch64.dmg" not in names:
        errors.append("versioned DMG asset missing")

    if manifest.get("version") != version:
        errors.append("latest.json version does not match the release tag")
    platforms = manifest.get("platforms")
    row = platforms.get(platform) if isinstance(platforms, dict) else None
    if not isinstance(row, dict):
        errors.append(f"latest.json has no {platform} platform entry")
    else:
        url = row.get("url")
        expected_url = f"https://github.com/{repository}/releases/download/{tag}/{archive}"
        if url != expected_url:
            errors.append("updater URL does not point to this tag's signed archive")
        signature = row.get("signature")
        if not isinstance(signature, str) or len(signature.strip()) < 80:
            errors.append("updater manifest has no plausible minisign signature")
        elif signature.strip() != signature_text.strip():
            errors.append("latest.json signature does not match the uploaded .sig file")

    return errors


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--release-info", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--signature", type=Path, required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--repository", required=True)
    parser.add_argument("--platform", default="darwin-aarch64")
    args = parser.parse_args()
    release = json.loads(args.release_info.read_text())
    manifest = json.loads(args.manifest.read_text())
    signature_text = args.signature.read_text()
    errors = validate(release, manifest, signature_text, tag=args.tag,
                      version=args.version, repository=args.repository, platform=args.platform)
    if errors:
        for error in errors:
            print(f"release verification failed: {error}")
        raise SystemExit(1)
    print("updater manifest, signature asset, version, platform, and draft state verified")


if __name__ == "__main__":
    main()
