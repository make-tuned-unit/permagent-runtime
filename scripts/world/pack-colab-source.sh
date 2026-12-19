#!/usr/bin/env bash
# Package a minimal, personal-data-free source tarball for Google Colab GPU baking.
#
# Usage:
#   scripts/world/pack-colab-source.sh [output.tar.gz]
#
# Defaults to ./permagent-world-colab-src.tar.gz in the current working directory.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${1:-$PWD/permagent-world-colab-src.tar.gz}"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

copy_rel() {
  local rel="$1"
  if [ -e "$ROOT/$rel" ]; then
    mkdir -p "$STAGE/$(dirname "$rel")"
    cp -R "$ROOT/$rel" "$STAGE/$rel"
  fi
}

# Generate the Habitat bake spec directly into the staging dir without mutating the repo tree.
node "$ROOT/scripts/world/export-habitat-bake-scene.mjs" "$STAGE/assets/world/forum/habitat-bake-scene.json"

# Blender generators + palette/tokens needed by build_solar_forum.py
copy_rel "scripts/blender/bake_aaa_world.py"
copy_rel "scripts/blender/build_solar_forum.py"
copy_rel "scripts/blender/forum_source_materials.py"
copy_rel "scripts/blender/forum_terrace.py"
copy_rel "scripts/blender/forum_habitat.py"
copy_rel "scripts/blender/forum_landform.py"
copy_rel "scripts/blender/forum_landscape.py"
copy_rel "scripts/blender/forum_celestial.py"
copy_rel "scripts/blender/forum_civic_planting.py"
copy_rel "scripts/blender/forum_meshgate.py"
copy_rel "scripts/blender/forum_towers.py"
copy_rel "ui/command-center/src/components/world/shared/palette.ts"
copy_rel "ui/command-center/src/styles/tokens.ts"
copy_rel "ui/command-center/src/components/world/forum/patrolRoutes.json"
copy_rel "ui/command-center/scripts/compress-world-glb.mjs"

# CC0 Poly Haven manifest (habitat-bake-scene.json was generated into $STAGE above)
copy_rel "docs/design/solar-forum/environment-sources.json"

# Crafted props & hero kit for Cycles AO baking
copy_rel "ui/command-center/public/world/garden-crafted"

mkdir -p "$(dirname "$OUT")"
COPYFILE_DISABLE=1 tar -czf "$OUT" -C "$STAGE" .
SIZE="$(du -h "$OUT" | awk '{print $1}')"
echo "Packed Colab source bundle -> $OUT ($SIZE)"
