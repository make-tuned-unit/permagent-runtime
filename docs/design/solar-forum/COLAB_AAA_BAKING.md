# Triple-A World Baking on Google Colab (Cycles OptiX GPU)

Permagent's live World runs locally at 60 fps inside Three.js / WKWebView with zero cloud rendering dependency. Google Colab compute units (A100 / L4 / T4) act as an offline GPU baking farm producing static lighting and surface assets under `ui/command-center/public/world/`.

## What gets baked

| Asset | Runtime consumer | Visual upgrade |
| --- | --- | --- |
| `world/env/{day,night}/sky.hdr` + `hdr-manifest.json` | `ForumEnvironment.tsx` (`HDRLoader` → `PMREMGenerator`) | Replaces 8-bit 512px PNG cube maps with true 32-bit float HDR Nishita sunrise + volumetric clouds & moonlit sky for bronze, water, glass, and character speculars |
| `world/lightmaps/habitat/{day-gi,night-gi,contact-ao}.webp` + `manifest.json` | `HabitatArchitecture.tsx` (`bakedLightmaps.ts`) | Path-traced multi-bounce Day GI, warm Night lantern bounce pools, and 2.8m Contact AO grounding every planter, column, arbor, bridge, and bench on the default Compact Habitat |
| `world/lightmaps/forum/{day-gi,night-gi,contact-ao}.webp` + UV2 `solar-forum.glb` | `ForumView.tsx` (`applyCampusLightmaps`) | Non-overlapping `UV2` (`TEXCOORD_1`) Cycles GI + AO atlas for the full Solar Forum campus |
| `world/garden-crafted/*.glb` | `HeroGardenKit.tsx`, `CraftedDesks.tsx`, `CraftedLibrary.tsx` | High-sample Cycles Ambient Occlusion wired into glTF 2.0 `occlusionTexture` |

All baked assets are **optional with graceful fallback**: builds without them render identically to the unbaked baseline.

## End-to-end steps

1. **Pack the source bundle on your Mac** (~10 MB):
   ```sh
   scripts/world/pack-colab-source.sh ~/Downloads/permagent-world-colab-src.tar.gz
   ```
2. **Open `scripts/colab/bake_solar_forum_aaa.ipynb` in Google Colab**:
   - Choose **Runtime → Change runtime type → A100 GPU** (recommended, ~4 min for `aaa` preset) or **L4 GPU** (~10 min).
   - Pick `PRESET` (`fast`, `aaa`, or `ultra`) and click **Runtime → Run all**.
   - Upload `permagent-world-colab-src.tar.gz` (or mount Google Drive).
   - Inspect the rendered contact sheet inline, then download `permagent-world-aaa-bake.tar.gz`.
3. **Import and verify locally**:
   ```sh
   node scripts/world/import-colab-bake.mjs ~/Downloads/permagent-world-aaa-bake.tar.gz
   cd ui/command-center && npm run typecheck && npx vitest run src/components/world/forum/
   ```
4. **Visual check**: verify Day and Night in the live World (and run `scripts/probe-black-rect.mjs` on Metal/WebKit to confirm zero black/white runs before shipping).
