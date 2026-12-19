#!/usr/bin/env python3
"""GPU-accelerated Cycles OptiX AAA World Baker for Permagent (Google Colab A100/L4/T4).

Runs headless inside Blender 4.2+ LTS / 4.3+ / 5.x to produce static, zero-runtime-cost
Triple-A lighting and material assets shipped inside `ui/command-center/public/world/`:

  1. `hdr`     — 32-bit float equirectangular Radiance HDR skies (`day` + `night`) with
                 physically-based Nishita atmosphere, volumetric golden-hour cumulus clouds,
                 starlit galactic night dome, and verified `hdr-manifest.json`.
  2. `habitat` — Path-traced multi-bounce Day GI, Night lantern GI, and 2.8m Contact AO maps
                 for the default Compact Habitat (`world/lightmaps/habitat/`), pixel-aligned
                 to Three.js world XZ coordinates via `habitat-bake-scene.json`.
  3. `campus`  — Full Solar Forum (`solar-forum.glb`) UV2 Lightmap Atlas (sRGB Day GI,
                 sRGB Night GI, Contact AO) plus re-exported `uv1`-bearing GLB compressed
                 with meshopt under the 20 MB runtime budget.
  4. `crafted` — High-sample Cycles Ambient Occlusion maps baked into the glTF 2.0
                 `occlusionTexture` slot of each `garden-crafted/*.glb` prop.
  5. `preview` — Labeled visual contact sheet (`previews/contact-sheet.png`) for instant
                 inspection inside Google Colab before downloading the archive.

Usage (inside Blender):
  blender --background --factory-startup --python-exit-code 1 \\
    --python scripts/blender/bake_aaa_world.py -- \\
    --root /content/work/src \\
    --out /content/work/bake-out \\
    --preset aaa \\
    --stages hdr,habitat,campus,crafted,preview
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import shutil
import subprocess
import sys
import urllib.request
from pathlib import Path

import bpy
import numpy as np
from mathutils import Vector

PRESETS = {
    "fast": {
        "hdr_w": 1024,
        "hdr_h": 512,
        "hdr_samples": 64,
        "habitat_size": 1024,
        "habitat_gi_samples": 128,
        "habitat_ao_samples": 32,
        "campus_size": 2048,
        "campus_samples": 96,
        "campus_ao_samples": 32,
        "crafted_size": 512,
        "crafted_samples": 32,
    },
    "aaa": {
        "hdr_w": 2048,
        "hdr_h": 1024,
        "hdr_samples": 192,
        "habitat_size": 2048,
        "habitat_gi_samples": 512,
        "habitat_ao_samples": 64,
        "campus_size": 4096,
        "campus_samples": 256,
        "campus_ao_samples": 64,
        "crafted_size": 1024,
        "crafted_samples": 64,
    },
    "ultra": {
        "hdr_w": 4096,
        "hdr_h": 2048,
        "hdr_samples": 384,
        "habitat_size": 4096,
        "habitat_gi_samples": 768,
        "habitat_ao_samples": 96,
        "campus_size": 4096,
        "campus_samples": 512,
        "campus_ao_samples": 96,
        "crafted_size": 2048,
        "crafted_samples": 96,
    },
}


def parse_args() -> argparse.Namespace:
    argv = sys.argv
    if "--" in argv:
        argv = argv[argv.index("--") + 1 :]
    else:
        argv = []
    parser = argparse.ArgumentParser(description="Bake AAA Cycles assets for Permagent World")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--preset", choices=sorted(PRESETS.keys()), default="aaa")
    parser.add_argument(
        "--stages",
        default="hdr,habitat,campus,crafted,preview",
        help="Comma-separated stages: hdr,habitat,campus,crafted,preview",
    )
    parser.add_argument(
        "--fetch-polyhaven",
        action="store_true",
        help="Download missing CC0 textures from environment-sources.json",
    )
    parser.add_argument("--gltf-transform", default="gltf-transform", help="Path to gltf-transform CLI")
    return parser.parse_args(argv)


def configure_cycles_gpu(scene: bpy.types.Scene) -> str:
    """Enable OptiX -> CUDA -> Metal -> CPU automatically for Colab or local runs."""
    scene.render.engine = "CYCLES"
    scene.cycles.use_denoising = True
    try:
        scene.cycles.denoiser = "OPENIMAGEDENOISE"
        scene.cycles.denoising_input_passes = "RGB_ALBEDO_NORMAL"
    except Exception:
        pass
    scene.cycles.max_bounces = 8
    scene.cycles.diffuse_bounces = 6
    scene.cycles.glossy_bounces = 4
    scene.cycles.transmission_bounces = 6
    scene.cycles.volume_bounces = 2
    scene.cycles.sample_clamp_direct = 10.0
    scene.cycles.sample_clamp_indirect = 5.0

    prefs = bpy.context.preferences.addons.get("cycles")
    if prefs is None:
        scene.cycles.device = "CPU"
        return "CPU"
    cprefs = prefs.preferences
    for backend in ("OPTIX", "CUDA", "METAL"):
        try:
            cprefs.compute_device_type = backend
            cprefs.get_devices()
            gpu_devices = [d for d in cprefs.devices if d.type != "CPU"]
            if gpu_devices:
                for dev in cprefs.devices:
                    dev.use = dev.type != "CPU"
                scene.cycles.device = "GPU"
                names = ", ".join(d.name for d in gpu_devices)
                print(f"[bake_aaa_world] Cycles GPU active: {backend} ({names})", flush=True)
                return f"{backend}:{names}"
        except Exception:
            continue
    scene.cycles.device = "CPU"
    print("[bake_aaa_world] No GPU backend available; using Cycles CPU", flush=True)
    return "CPU"


def reset_scene() -> bpy.types.Scene:
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    scene.unit_settings.system = "METRIC"
    scene.view_settings.view_transform = "AgX"
    scene.view_settings.exposure = 0.0
    return scene


def three_to_blender(pt: list[float] | tuple[float, float, float]) -> Vector:
    """Rigid +90deg X rotation matching glTF export_yup=True: (x, y, z)_three -> (x, -z, y)_blender."""
    return Vector((float(pt[0]), -float(pt[2]), float(pt[1])))


def rgba_mix(nt: bpy.types.NodeTree, blend_type: str = "MIX"):
    """Blender 4.2+ safe ShaderNodeMix helper returning (node, factor_in, a_in, b_in, out_color).

    Selects explicit RGBA-typed sockets instead of ambiguous string names shared
    with Float/Vector sockets on ShaderNodeMix.
    """
    node = nt.nodes.new("ShaderNodeMix")
    node.data_type = "RGBA"
    node.blend_type = blend_type
    factor_in = node.inputs[0]
    rgba_ins = [s for s in node.inputs if s.type == "RGBA"]
    rgba_out = [s for s in node.outputs if s.type == "RGBA"][0]
    return node, factor_in, rgba_ins[0], rgba_ins[1], rgba_out


def read_image_rgba_topdown(bl_img: bpy.types.Image) -> np.ndarray:
    """Fast vectorized read of a Blender image into top-down float32 (H, W, 4)."""
    w, h = bl_img.size[0], bl_img.size[1]
    buf = np.empty(w * h * 4, dtype=np.float32)
    bl_img.pixels.foreach_get(buf)
    # Blender stores rows bottom-to-top; flip vertically for standard top-down PNG/WebP.
    return buf.reshape((h, w, 4))[::-1, :, :]


def save_rgb_array(rgb_u8: np.ndarray, dest_path: Path, prefer_webp: bool = True) -> Path:
    """Save a top-down uint8 (H, W, 3) RGB array as WebP (with Pillow) or PNG (Blender fallback)."""
    dest_path.parent.mkdir(parents=True, exist_ok=True)
    try:
        from PIL import Image as PilImage

        pil = PilImage.fromarray(rgb_u8, mode="RGB")
        if prefer_webp:
            out = dest_path.with_suffix(".webp")
            pil.save(out, format="WEBP", quality=92, method=5)
            return out
        out = dest_path.with_suffix(".png")
        pil.save(out, format="PNG", optimize=True)
        return out
    except ImportError:
        out = dest_path.with_suffix(".png")
        h, w, _ = rgb_u8.shape
        rgba = np.ones((h, w, 4), dtype=np.float32)
        rgba[:, :, :3] = rgb_u8[::-1, :, :].astype(np.float32) / 255.0
        tmp = bpy.data.images.new("_encoded_tmp", width=w, height=h, alpha=False, float_buffer=False)
        tmp.colorspace_settings.name = "Non-Color"
        tmp.pixels.foreach_set(rgba.ravel())
        tmp.filepath_raw = str(out)
        tmp.file_format = "PNG"
        tmp.save()
        bpy.data.images.remove(tmp)
        return out


def save_gray_array(gray_u8: np.ndarray, dest_path: Path, prefer_webp: bool = True) -> Path:
    """Save a top-down uint8 (H, W) grayscale array as WebP or PNG."""
    dest_path.parent.mkdir(parents=True, exist_ok=True)
    try:
        from PIL import Image as PilImage

        pil = PilImage.fromarray(gray_u8, mode="L")
        if prefer_webp:
            out = dest_path.with_suffix(".webp")
            pil.save(out, format="WEBP", quality=92, method=5)
            return out
        out = dest_path.with_suffix(".png")
        pil.save(out, format="PNG", optimize=True)
        return out
    except ImportError:
        rgb_u8 = np.repeat(gray_u8[:, :, None], 3, axis=2)
        return save_rgb_array(rgb_u8, dest_path, prefer_webp=False)


def save_hdr_scaled_image(
    bl_img: bpy.types.Image,
    dest_path: Path,
    hdr_scale: float = 2.4,
    prefer_webp: bool = True,
) -> Path:
    """Encode linear HDR Cycles pixels via gamma-2.0 soft-HDR (`sqrt(clamp(rgb/hdr_scale,0,1))`).

    Matches `bakedLightmaps.ts`: `linearGi = encodedGi * encodedGi * uHabitatGiHdrScale`.
    """
    rgba = read_image_rgba_topdown(bl_img)
    lin = np.clip(rgba[:, :, :3] / max(hdr_scale, 1e-4), 0.0, 1.0)
    enc = np.sqrt(lin)
    rgb_u8 = np.clip(np.rint(enc * 255.0), 0, 255).astype(np.uint8)
    return save_rgb_array(rgb_u8, dest_path, prefer_webp=prefer_webp)


def save_srgb_lightmap_image(
    bl_img: bpy.types.Image,
    dest_path: Path,
    exposure_scale: float = 1.5,
    prefer_webp: bool = True,
) -> Path:
    """Encode linear irradiance into true sRGB `[0, 1]` for Three.js built-in `mat.lightMap`.

    Three.js decodes `SRGBColorSpace` lightMap back to linear and scales by `lightMapIntensity`.
    """
    rgba = read_image_rgba_topdown(bl_img)
    lin = np.clip(rgba[:, :, :3] / max(exposure_scale, 1e-4), 0.0, 1.0)
    srgb = np.where(lin <= 0.0031308, lin * 12.92, 1.055 * np.power(lin, 1.0 / 2.4) - 0.055)
    rgb_u8 = np.clip(np.rint(srgb * 255.0), 0, 255).astype(np.uint8)
    return save_rgb_array(rgb_u8, dest_path, prefer_webp=prefer_webp)


def save_ao_image(bl_img: bpy.types.Image, dest_path: Path, prefer_webp: bool = True) -> Path:
    """Save linear Cycles AO clamped cleanly to `[0.14, 1.0]` in BOTH Pillow and fallback paths."""
    rgba = read_image_rgba_topdown(bl_img)
    lum = np.mean(rgba[:, :, :3], axis=2)
    clamped = np.clip(lum, 0.14, 1.0)
    gray_u8 = np.clip(np.rint(clamped * 255.0), 0, 255).astype(np.uint8)
    return save_gray_array(gray_u8, dest_path, prefer_webp=prefer_webp)


def build_day_world_nodes(
    world: bpy.types.World,
    sun_dir_three: list[float],
    sun_disc: bool = True,
) -> None:
    """Physically-based Nishita golden-hour sky aligned with Three.js HABITAT_SUN_DIR.

    Set `sun_disc=False` when baking indirect GI alongside an explicit Cycles SUN lamp
    so direct solar energy is never double-counted.
    """
    world.use_nodes = True
    nt = world.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputWorld")
    bg = nt.nodes.new("ShaderNodeBackground")
    sky = nt.nodes.new("ShaderNodeTexSky")
    sky_enums = {item.identifier for item in sky.bl_rna.properties["sky_type"].enum_items}
    if "NISHITA" in sky_enums:
        sky.sky_type = "NISHITA"
    elif "MULTIPLE_SCATTERING" in sky_enums:
        sky.sky_type = "MULTIPLE_SCATTERING"
    sky.sun_disc = sun_disc
    sun_bl = three_to_blender(sun_dir_three).normalized()
    elev = math.asin(max(-0.99, min(0.99, sun_bl.z)))
    # Empirically verified in Blender 4.x/5.x: sun_rotation=0 points along +Y, +90deg along +X
    # (x = sin(rot), y = cos(rot)), so atan2(sun_bl.x, sun_bl.y) places the sun disc exactly at sun_bl.
    azim = math.atan2(sun_bl.x, sun_bl.y)
    sky.sun_elevation = max(0.06, elev)
    sky.sun_rotation = azim
    sky.sun_intensity = 0.85
    sky.sun_size = math.radians(1.1)
    sky.altitude = 120.0
    if hasattr(sky, "air_density"):
        sky.air_density = 1.35
    if hasattr(sky, "dust_density"):
        sky.dust_density = 1.75
    elif hasattr(sky, "aerosol_density"):
        sky.aerosol_density = 1.75
    if hasattr(sky, "ozone_density"):
        sky.ozone_density = 1.3

    # Warm coastal ground bounce below the horizon so lower-hemisphere reflections
    # carry warm sandstone + teal sea tones instead of flat grey.
    texcoord = nt.nodes.new("ShaderNodeTexCoord")
    sep = nt.nodes.new("ShaderNodeSeparateXYZ")
    map_range = nt.nodes.new("ShaderNodeMapRange")
    map_range.inputs["From Min"].default_value = -0.06
    map_range.inputs["From Max"].default_value = 0.02
    mix, mix_fac, mix_a, mix_b, mix_out = rgba_mix(nt, "MIX")
    mix_a.default_value = (0.36, 0.30, 0.23, 1.0)
    bg.inputs["Strength"].default_value = 0.9

    nt.links.new(texcoord.outputs["Generated"], sep.inputs["Vector"])
    nt.links.new(sep.outputs["Z"], map_range.inputs["Value"])
    nt.links.new(map_range.outputs["Result"], mix_fac)
    nt.links.new(sky.outputs["Color"], mix_b)
    nt.links.new(mix_out, bg.inputs["Color"])
    nt.links.new(bg.outputs["Background"], out.inputs["Surface"])


def build_night_world_nodes(world: bpy.types.World) -> None:
    """Deep moonlit starfield dome with warm lantern-glow lower horizon bounce."""
    world.use_nodes = True
    nt = world.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputWorld")
    bg = nt.nodes.new("ShaderNodeBackground")
    texcoord = nt.nodes.new("ShaderNodeTexCoord")
    sep = nt.nodes.new("ShaderNodeSeparateXYZ")

    # Vertical gradient: warm amber terrace bounce -> indigo moonlit horizon -> deep zenith
    grad_map = nt.nodes.new("ShaderNodeMapRange")
    grad_map.inputs["From Min"].default_value = -0.35
    grad_map.inputs["From Max"].default_value = 0.85
    ramp = nt.nodes.new("ShaderNodeValToRGB")
    e0 = ramp.color_ramp.elements[0]
    e0.position = 0.0
    e0.color = (0.20, 0.11, 0.05, 1.0)
    e1 = ramp.color_ramp.elements[1]
    e1.position = 0.32
    e1.color = (0.08, 0.16, 0.32, 1.0)
    e2 = ramp.color_ramp.elements.new(0.65)
    e2.color = (0.015, 0.035, 0.095, 1.0)
    e3 = ramp.color_ramp.elements.new(1.0)
    e3.color = (0.005, 0.012, 0.035, 1.0)

    # Subtle crisp starfield (scale tuned for 2K/4K equirectangular without aliasing)
    voronoi = nt.nodes.new("ShaderNodeTexVoronoi")
    voronoi.inputs["Scale"].default_value = 140.0
    star_ramp = nt.nodes.new("ShaderNodeValToRGB")
    star_ramp.color_ramp.elements[0].position = 0.0
    star_ramp.color_ramp.elements[0].color = (2.2, 2.4, 3.0, 1.0)
    star_ramp.color_ramp.elements[1].position = 0.035
    star_ramp.color_ramp.elements[1].color = (0.0, 0.0, 0.0, 1.0)

    up_mask = nt.nodes.new("ShaderNodeMapRange")
    up_mask.inputs["From Min"].default_value = 0.06
    up_mask.inputs["From Max"].default_value = 0.25

    _, mul_fac, mul_a, mul_b, mul_out = rgba_mix(nt, "MULTIPLY")
    mul_fac.default_value = 1.0

    _, add_fac, add_a, add_b, add_out = rgba_mix(nt, "ADD")
    add_fac.default_value = 1.0

    bg.inputs["Strength"].default_value = 1.0

    nt.links.new(texcoord.outputs["Generated"], sep.inputs["Vector"])
    nt.links.new(sep.outputs["Z"], grad_map.inputs["Value"])
    nt.links.new(grad_map.outputs["Result"], ramp.inputs["Fac"])
    nt.links.new(texcoord.outputs["Generated"], voronoi.inputs["Vector"])
    nt.links.new(voronoi.outputs["Distance"], star_ramp.inputs["Fac"])
    nt.links.new(sep.outputs["Z"], up_mask.inputs["Value"])
    nt.links.new(star_ramp.outputs["Color"], mul_a)
    nt.links.new(up_mask.outputs["Result"], mul_b)
    nt.links.new(ramp.outputs["Color"], add_a)
    nt.links.new(mul_out, add_b)
    nt.links.new(add_out, bg.inputs["Color"])
    nt.links.new(bg.outputs["Background"], out.inputs["Surface"])


def add_volumetric_cloud_shell(scene: bpy.types.Scene) -> None:
    """Add a subtle sunlit golden-hour cumulus cloud layer in the upper dome.

    Uses normalized `Generated` `[0, 1]` coordinates (NOT meter-scale `Object`
    coordinates) and low optical density so clouds glow gold overhead without
    blocking the low sunrise sun disc.
    """
    bpy.ops.mesh.primitive_uv_sphere_add(segments=48, ring_count=24, radius=180.0, location=(0, 0, 12.0))
    dome = bpy.context.active_object
    dome.name = "GoldenHourCloudShell"
    dome.scale = (1.0, 1.0, 0.42)
    mat = bpy.data.materials.new("VolumetricClouds")
    mat.use_nodes = True
    nt = mat.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    vol = nt.nodes.new("ShaderNodeVolumePrincipled")
    vol.inputs["Color"].default_value = (1.0, 0.94, 0.86, 1.0)
    vol.inputs["Anisotropy"].default_value = 0.65

    tc = nt.nodes.new("ShaderNodeTexCoord")
    noise = nt.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 4.5
    noise.inputs["Detail"].default_value = 6.0
    noise.inputs["Roughness"].default_value = 0.55

    sep = nt.nodes.new("ShaderNodeSeparateXYZ")
    # Generated Z is 0 at bottom of ellipsoid, 0.5 at equator, 1.0 at zenith.
    # Band wispy clouds between 0.58 and 0.94 so both the low sunrise sun and zenith stay clear.
    lower_fade = nt.nodes.new("ShaderNodeMapRange")
    lower_fade.clamp = True
    lower_fade.inputs["From Min"].default_value = 0.58
    lower_fade.inputs["From Max"].default_value = 0.72

    upper_fade = nt.nodes.new("ShaderNodeMapRange")
    upper_fade.clamp = True
    upper_fade.inputs["From Min"].default_value = 0.84
    upper_fade.inputs["From Max"].default_value = 0.96
    upper_fade.inputs["To Min"].default_value = 1.0
    upper_fade.inputs["To Max"].default_value = 0.0

    band_mul = nt.nodes.new("ShaderNodeMath")
    band_mul.operation = "MULTIPLY"

    thresh = nt.nodes.new("ShaderNodeMapRange")
    thresh.clamp = True
    thresh.inputs["From Min"].default_value = 0.58
    thresh.inputs["From Max"].default_value = 0.82
    thresh.inputs["To Min"].default_value = 0.0
    thresh.inputs["To Max"].default_value = 0.0045

    mul = nt.nodes.new("ShaderNodeMath")
    mul.operation = "MULTIPLY"

    nt.links.new(tc.outputs["Generated"], noise.inputs["Vector"])
    nt.links.new(tc.outputs["Generated"], sep.inputs["Vector"])
    nt.links.new(sep.outputs["Z"], lower_fade.inputs["Value"])
    nt.links.new(sep.outputs["Z"], upper_fade.inputs["Value"])
    nt.links.new(lower_fade.outputs["Result"], band_mul.inputs[0])
    nt.links.new(upper_fade.outputs["Result"], band_mul.inputs[1])
    nt.links.new(noise.outputs["Fac"], thresh.inputs["Value"])
    nt.links.new(thresh.outputs["Result"], mul.inputs[0])
    nt.links.new(band_mul.outputs["Value"], mul.inputs[1])
    nt.links.new(mul.outputs["Value"], vol.inputs["Density"])
    nt.links.new(vol.outputs["Volume"], out.inputs["Volume"])
    dome.data.materials.append(mat)


def stage_hdr(spec: dict, out_dir: Path, preset: dict) -> None:
    """Bake 32-bit float equirectangular HDR skies for Day and Night."""
    print("[stage:hdr] Baking 32-bit HDR equirectangular environments...", flush=True)
    for appearance in ("day", "night"):
        scene = reset_scene()
        backend = configure_cycles_gpu(scene)
        scene.cycles.samples = preset["hdr_samples"]
        scene.render.resolution_x = preset["hdr_w"]
        scene.render.resolution_y = preset["hdr_h"]
        scene.render.resolution_percentage = 100

        world = bpy.data.worlds.new(f"ForumHdr_{appearance}")
        scene.world = world
        if appearance == "day":
            build_day_world_nodes(world, spec["sunDirThree"], sun_disc=True)
            add_volumetric_cloud_shell(scene)
        else:
            build_night_world_nodes(world)

        bpy.ops.object.camera_add(location=(0.0, 0.0, 6.0))
        cam = bpy.context.active_object
        # Three.js equirectUv(dir) maps +X to u=0.50 and +Z (Blender -Y) to u=0.75.
        # Rotating the Blender panoramic camera -90deg around Z aligns forward (+X) to u=0.50.
        cam.rotation_euler = (math.radians(90.0), 0.0, math.radians(-90.0))
        cam.data.type = "PANO"
        cam.data.panorama_type = "EQUIRECTANGULAR"
        scene.camera = cam

        env_dir = out_dir / "world" / "env" / appearance
        env_dir.mkdir(parents=True, exist_ok=True)
        hdr_path = env_dir / "sky.hdr"
        scene.render.image_settings.file_format = "HDR"
        scene.render.image_settings.color_mode = "RGB"
        scene.render.filepath = str(hdr_path)
        bpy.ops.render.render(write_still=True)

        preview_dir = out_dir / "previews"
        preview_dir.mkdir(parents=True, exist_ok=True)
        scene.render.resolution_x = 1024
        scene.render.resolution_y = 512
        scene.cycles.samples = max(32, preset["hdr_samples"] // 3)
        scene.render.image_settings.file_format = "PNG"
        scene.view_settings.view_transform = "AgX"
        scene.view_settings.exposure = -0.3 if appearance == "day" else 0.35
        scene.render.filepath = str(preview_dir / f"hdr-{appearance}.png")
        bpy.ops.render.render(write_still=True)

        manifest = {
            "schema": "permagent.forum.hdr-environment.v1",
            "appearance": appearance,
            "file": "sky.hdr",
            "width": preset["hdr_w"],
            "height": preset["hdr_h"],
            "intensity": 1.0 if appearance == "day" else 0.58,
            "source": {
                "engine": f"Blender {bpy.app.version_string} Cycles ({backend})",
                "samples": preset["hdr_samples"],
            },
        }
        (env_dir / "hdr-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
        print(f"[stage:hdr] Wrote {hdr_path} ({hdr_path.stat().st_size // 1024} KB)", flush=True)


def habitat_height(z: float) -> float:
    return 0.0 if z >= -8.0 else 3.4 if z <= -14.0 else (-8.0 - z) * (3.4 / 6.0)


def point_on_habitat_footprint(x: float, z: float, spec: dict, margin: float = 0.6) -> bool:
    """True when (x, z) lies on the main terrace, north bridge, or observatory pad."""
    # Main rounded terrace: |x|<=16, z in [-28, 16], corner radius 4
    qx = max(abs(x) - 12.0, 0.0)
    qz = max(abs(z + 6.0) - 18.0, 0.0)
    if math.hypot(qx, qz) <= 4.0 + margin and abs(x) <= 16.0 + margin and -28.0 - margin <= z <= 16.0 + margin:
        return True
    br = spec["observatoryWing"]["bridge"]
    if br["x0"] - margin <= x <= br["x1"] + margin and br["z0"] - margin <= z <= br["z1"] + margin:
        return True
    pad = spec["observatoryWing"]["pad"]
    hx = pad["hx"] + margin
    hz = pad["hz"] + margin
    r = pad["corner"] + margin
    if abs(x - pad["cx"]) <= hx and abs(z - pad["cz"]) <= hz:
        dx = max(abs(x - pad["cx"]) - (hx - r), 0.0)
        dz = max(abs(z - pad["cz"]) - (hz - r), 0.0)
        if math.hypot(dx, dz) <= r:
            return True
    return False


def make_simple_mat(name: str, rgb: tuple[float, float, float], rough: float = 0.8, metal: float = 0.0) -> bpy.types.Material:
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    bsdf = mat.node_tree.nodes.get("Principled BSDF")
    bsdf.inputs["Base Color"].default_value = (*rgb, 1.0)
    bsdf.inputs["Roughness"].default_value = rough
    bsdf.inputs["Metallic"].default_value = metal
    return mat


def add_box_three(name: str, center_three: list[float], size_three: list[float], mat: bpy.types.Material, rot_y_three: float = 0.0) -> bpy.types.Object:
    bpy.ops.mesh.primitive_cube_add(size=1.0, location=three_to_blender(center_three))
    obj = bpy.context.active_object
    obj.name = name
    obj.scale = (size_three[0], size_three[2], size_three[1])
    obj.rotation_euler = (0.0, 0.0, rot_y_three)
    obj.data.materials.append(mat)
    return obj


def add_cyl_three(name: str, center_three: list[float], radius: float, height: float, mat: bpy.types.Material, verts: int = 24) -> bpy.types.Object:
    bpy.ops.mesh.primitive_cylinder_add(vertices=verts, radius=radius, depth=height, location=three_to_blender(center_three))
    obj = bpy.context.active_object
    obj.name = name
    obj.data.materials.append(mat)
    return obj


def build_habitat_terrace_bake_target(spec: dict, mat: bpy.types.Material) -> bpy.types.Object:
    """Create an elevation-matched mesh masked strictly to the real terrace/bridge/wing footprint."""
    bounds = spec["bounds"]
    min_x, max_x = bounds["minX"], bounds["maxX"]
    min_z, max_z = bounds["minZ"], bounds["maxZ"]
    nx, nz = 84, 156
    verts = []
    uvs = []
    for iz in range(nz + 1):
        vz = iz / nz
        z_three = min_z + vz * (max_z - min_z)
        y_three = 3.4 if z_three <= -28.0 else habitat_height(z_three)
        for ix in range(nx + 1):
            ux = ix / nx
            x_three = min_x + ux * (max_x - min_x)
            verts.append(three_to_blender((x_three, y_three + 0.015, z_three)))
            uvs.append((ux, vz))
    stride = nx + 1
    faces = []
    for iz in range(nz):
        z_mid = min_z + ((iz + 0.5) / nz) * (max_z - min_z)
        for ix in range(nx):
            x_mid = min_x + ((ix + 0.5) / nx) * (max_x - min_x)
            if not point_on_habitat_footprint(x_mid, z_mid, spec):
                continue
            a = iz * stride + ix
            b = a + 1
            c = a + stride + 1
            d = a + stride
            faces.append((a, d, c, b))
    mesh = bpy.data.meshes.new("HabitatTerraceBakeSurface")
    mesh.from_pydata(verts, [], faces)
    mesh.update()
    uv_layer = mesh.uv_layers.new(name="WorldPlanarUV")
    mesh.uv_layers.active = uv_layer
    for poly in mesh.polygons:
        for li in poly.loop_indices:
            vi = mesh.loops[li].vertex_index
            uv_layer.data[li].uv = uvs[vi]
    obj = bpy.data.objects.new("HabitatTerraceBakeSurface", mesh)
    bpy.context.scene.collection.objects.link(obj)
    obj.data.materials.append(mat)
    return obj


def build_habitat_occluders(spec: dict) -> None:
    """Build faithful architectural occluders & bounce surfaces matching HabitatArchitecture.tsx."""
    stone = make_simple_mat("OccStone", (0.68, 0.59, 0.44), 0.88)
    wood = make_simple_mat("OccWood", (0.28, 0.16, 0.09), 0.75)
    bronze = make_simple_mat("OccBronze", (0.45, 0.30, 0.16), 0.42, 0.65)
    cloth = make_simple_mat("OccCloth", (0.76, 0.70, 0.52), 0.92)
    foliage = make_simple_mat("OccFoliage", (0.14, 0.28, 0.10), 0.82)
    soil = make_simple_mat("OccSoil", (0.14, 0.15, 0.10), 0.95)

    # Great Solar Arch (z = -12)
    arch = spec["greatArch"]
    for i in range(48):
        a = (i + 0.5) / 48.0 * math.pi
        x = arch["radiusX"] * math.cos(a)
        y = arch["baseY"] + arch["radiusY"] * math.sin(a)
        seg_len = math.hypot(arch["radiusX"] * math.sin(a), arch["radiusY"] * math.cos(a)) * math.pi / 48.0
        add_box_three(f"GreatArch_{i}", [x, y, arch["z"]], [seg_len * 1.05, 0.45, arch["thickness"]], stone)

    # Arrival Arbor (cantilevered ribs + timber slats)
    arbor = spec["arrivalArbor"]
    for z in (arbor["zMin"], arbor["zMax"]):
        add_cyl_three(f"ArborPost_{z}", [arbor["xMin"], 1.5, z], 0.12, 3.0, bronze, 12)
    x = arbor["xMin"] + 0.5
    idx = 0
    while x < arbor["xMax"]:
        y = 3.6 + (1.0 - abs(x + 4.0) / 4.0) * 0.25
        add_box_three(
            f"ArborSlat_{idx}",
            [x, y, (arbor["zMin"] + arbor["zMax"]) / 2.0],
            [0.14, 0.12, arbor["zMax"] - arbor["zMin"] + 0.2],
            wood,
        )
        x += 0.6
        idx += 1

    # Archive Pavilion (back wall + heavy stone roof + shelves + columns)
    ap = spec["archivePavilion"]
    add_box_three("ArchiveBackWall", [-10.0, 5.0, -23.0], [8.0, 3.2, 0.35], stone)
    add_box_three("ArchiveRoof", [-10.0, ap["roofY"], -19.4], [8.6, 0.35, 7.9], stone)
    for sx in (-13.0, -10.0, -7.0):
        add_box_three(f"ArchiveBooks_{sx}", [sx, 4.8, -22.3], [2.6, 2.8, 0.54], wood)
    for cx in (-14.0, -6.0):
        add_cyl_three(f"ArchiveCol_{cx}", [cx, 5.2, -16.0], 0.27, 3.6, stone, 16)

    # Maker Workshop (canopy + back wall + pillars)
    wp = spec["workshopPavilion"]
    add_box_three("WorkshopRoof", [10.5, wp["roofY"], -19.0], [7.7, 0.18, 6.8], cloth)
    add_box_three("WorkshopBack", [11.0, 4.7, -22.4], [6.0, 2.4, 0.16], wood)
    for wx in (7.0, 14.0):
        for wz in (-16.0, -22.0):
            add_cyl_three(f"WorkshopPillar_{wx}_{wz}", [wx, 5.1, wz], 0.11, 3.4, bronze, 12)

    # Observatory Dome Pillars + Plinth + Benches
    obs_h = spec["observatoryWing"]["height"]
    for ox in (-0.2, 8.8):
        for oz in (-21.7, -26.3):
            add_cyl_three(f"ObsPillar_{ox}_{oz}", [ox, 4.5, oz], 0.10, 2.2, bronze, 12)
    pl = spec["observatoryWing"]["plinth"]
    add_cyl_three("ObsPlinth", [pl["x"], obs_h + pl["height"] / 2.0, pl["z"]], pl["radius"], pl["height"], stone, 32)
    for bi, bench in enumerate(spec["observatoryWing"]["benches"]):
        add_box_three(f"ObsBench_{bi}", [bench["x"], obs_h + 0.45, bench["z"]], [3.4, 0.9, 0.75], wood)

    # Commons Table & Hollow Water Court walls (matching HabitatArchitecture.tsx)
    tbl = spec["commonsTable"]
    add_cyl_three("CommonsTableTop", [tbl["position"][0], tbl["height"], tbl["position"][2]], tbl["radius"], 0.14, wood, 32)
    add_cyl_three("CommonsTableBase", [tbl["position"][0], tbl["height"] / 2.0, tbl["position"][2]], 0.35, tbl["height"], bronze, 16)
    add_box_three("UpperBasinWest", [2.34, 0.61, -8.0], [0.28, 1.22, 3.2], stone)
    add_box_three("UpperBasinEast", [5.66, 0.61, -8.0], [0.28, 1.22, 3.2], stone)
    add_box_three("UpperBasinNorth", [4.0, 0.61, -9.46], [3.04, 1.22, 0.28], stone)
    add_box_three("UpperBasinSouth", [4.0, 0.55, -6.54], [3.04, 1.1, 0.28], stone)
    for xw in (2.0, 6.0):
        add_box_three(f"PoolWall_{xw}", [xw, 0.18, -2.0], [0.24, 0.36, 6.25], stone)

    # Raised Planting Beds (matching elliptical scaling on both curb and soil)
    for bi, bed in enumerate(spec["beds"]):
        rmax = max(bed["rx"], bed["rz"])
        scale_xy = (bed["rx"] / rmax, bed["rz"] / rmax, 1.0)
        curb = add_cyl_three(f"Bed_{bi}", [bed["x"], bed["y"] + 0.24, bed["z"]], rmax * 0.88, 0.48, stone, 20)
        curb.scale = scale_xy
        bed_soil = add_cyl_three(f"BedSoil_{bi}", [bed["x"], bed["y"] + 0.42, bed["z"]], rmax * 0.80, 0.14, soil, 16)
        bed_soil.scale = scale_xy

    # Station Desks
    for st in spec["stations"]:
        add_box_three(f"Desk_{st['id']}", [st["x"], st["y"] + 0.45, st["z"] - 0.90], [1.9, 0.89, 0.72], wood)

    # Tree Canopies (dappled foliage bounce + shadow occlusion)
    for ci, tree in enumerate(spec["canopies"]):
        s = tree["scale"]
        add_cyl_three(f"Trunk_{ci}", [tree["x"], tree["y"] + 1.4 * s, tree["z"]], 0.16 * s, 2.8 * s, wood, 10)
        bpy.ops.mesh.primitive_ico_sphere_add(
            subdivisions=2,
            radius=1.55 * s,
            location=three_to_blender((tree["x"], tree["y"] + 3.4 * s, tree["z"])),
        )
        crown = bpy.context.active_object
        crown.name = f"Canopy_{ci}"
        crown.scale = (1.1, 1.05, 0.72)
        crown.data.materials.append(foliage)


def attach_bake_image_node(mat: bpy.types.Material, bl_img: bpy.types.Image) -> bpy.types.ShaderNodeTexImage:
    nt = mat.node_tree
    node = nt.nodes.new("ShaderNodeTexImage")
    node.image = bl_img
    node.select = True
    nt.nodes.active = node
    return node


def bake_distance_ao(
    scene: bpy.types.Scene,
    targets: list[bpy.types.Object],
    bl_img: bpy.types.Image,
    ao_distance: float = 2.8,
    ao_node_samples: int = 4,
) -> None:
    """Blender 4.2+ safe distance-bounded Contact AO bake using ShaderNodeAmbientOcclusion -> EMIT.

    Blender 4.2 removed `world.light_settings.distance`, so `bake(type='AO')` no longer
    respects a custom world distance. Wiring `ShaderNodeAmbientOcclusion(distance=2.8)`
    into an Emission shader and baking `EMIT` works identically on Blender 4.2, 4.3, and 5.x.
    """
    ao_mat = bpy.data.materials.new("_TempContactAOBakeMat")
    ao_mat.use_nodes = True
    nt = ao_mat.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    emit = nt.nodes.new("ShaderNodeEmission")
    ao = nt.nodes.new("ShaderNodeAmbientOcclusion")
    ao.samples = ao_node_samples
    ao.inputs["Distance"].default_value = ao_distance
    nt.links.new(ao.outputs["AO"], emit.inputs["Color"])
    nt.links.new(emit.outputs["Emission"], out.inputs["Surface"])
    attach_bake_image_node(ao_mat, bl_img)

    saved = []
    try:
        for obj in targets:
            saved.append((obj, list(obj.data.materials)))
            obj.data.materials.clear()
            obj.data.materials.append(ao_mat)
        scene.render.bake.use_clear = True
        bpy.ops.object.bake(type="EMIT")
    finally:
        for obj, mats in saved:
            obj.data.materials.clear()
            for m in mats:
                obj.data.materials.append(m)
        bpy.data.materials.remove(ao_mat)


def stage_habitat(spec: dict, out_dir: Path, preset: dict) -> None:
    """Path-trace Compact Habitat Day GI, Night Lantern GI, and 2.8m Contact AO."""
    print("[stage:habitat] Baking Compact Habitat Cycles GI & Contact AO...", flush=True)
    lm_dir = out_dir / "world" / "lightmaps" / "habitat"
    lm_dir.mkdir(parents=True, exist_ok=True)
    size = preset["habitat_size"]
    hdr_scale = 2.4

    scene = reset_scene()
    backend = configure_cycles_gpu(scene)
    bake_mat = make_simple_mat("HabitatBakeTargetMat", (0.76, 0.71, 0.62), 0.90)
    target = build_habitat_terrace_bake_target(spec, bake_mat)
    build_habitat_occluders(spec)

    for obj in scene.objects:
        obj.select_set(False)
    target.select_set(True)
    bpy.context.view_layer.objects.active = target
    scene.render.bake.margin = 12
    scene.render.bake.use_clear = True

    world = bpy.data.worlds.new("HabitatBakeWorld")
    scene.world = world

    # 1. Distance-bounded Contact AO (2.8 m)
    scene.cycles.samples = preset["habitat_ao_samples"]
    ao_img = bpy.data.images.new("habitat_contact_ao", width=size, height=size, alpha=False, float_buffer=True)
    bake_distance_ao(scene, [target], ao_img, ao_distance=2.8, ao_node_samples=4)
    ao_out = save_ao_image(ao_img, lm_dir / "contact-ao")
    bpy.data.images.remove(ao_img)
    print(f"[stage:habitat] Wrote {ao_out}", flush=True)

    # 2. Day Multi-Bounce Indirect GI (Nishita sky without disc + explicit golden sunrise sun)
    scene.cycles.samples = preset["habitat_gi_samples"]
    build_day_world_nodes(world, spec["sunDirThree"], sun_disc=False)
    bpy.ops.object.light_add(type="SUN", location=(0, 0, 30))
    day_sun = bpy.context.active_object
    sun_bl = three_to_blender(spec["sunDirThree"]).normalized()
    day_sun.rotation_euler = (-sun_bl).to_track_quat("-Z", "Y").to_euler()
    day_sun.data.energy = 4.2
    day_sun.data.color = (1.0, 0.82, 0.62)
    day_sun.data.angle = math.radians(1.5)

    for obj in scene.objects:
        obj.select_set(obj == target)
    bpy.context.view_layer.objects.active = target

    day_img = bpy.data.images.new("habitat_day_gi", width=size, height=size, alpha=False, float_buffer=True)
    day_node = attach_bake_image_node(bake_mat, day_img)
    scene.render.bake.use_pass_direct = False
    scene.render.bake.use_pass_indirect = True
    scene.render.bake.use_pass_color = False
    bpy.ops.object.bake(type="DIFFUSE")
    day_out = save_hdr_scaled_image(day_img, lm_dir / "day-gi", hdr_scale=hdr_scale)
    bake_mat.node_tree.nodes.remove(day_node)
    bpy.data.images.remove(day_img)
    bpy.data.objects.remove(day_sun, do_unlink=True)
    print(f"[stage:habitat] Wrote {day_out}", flush=True)

    # 3. Night Warm Lantern Pools + Indirect Bounce
    build_night_world_nodes(world)
    created_lights = []
    for light_cfg in spec["nightLights"]:
        bpy.ops.object.light_add(type="POINT", location=three_to_blender(light_cfg["position"]))
        lo = bpy.context.active_object
        lo.name = light_cfg["name"]
        lo.data.energy = float(light_cfg["energy"])
        lo.data.color = tuple(light_cfg["color"])
        lo.data.shadow_soft_size = float(light_cfg["radius"])
        created_lights.append(lo)

    for obj in scene.objects:
        obj.select_set(obj == target)
    bpy.context.view_layer.objects.active = target

    night_img = bpy.data.images.new("habitat_night_gi", width=size, height=size, alpha=False, float_buffer=True)
    night_node = attach_bake_image_node(bake_mat, night_img)
    scene.render.bake.use_pass_direct = True
    scene.render.bake.use_pass_indirect = True
    scene.render.bake.use_pass_color = False
    bpy.ops.object.bake(type="DIFFUSE")
    night_out = save_hdr_scaled_image(night_img, lm_dir / "night-gi", hdr_scale=hdr_scale)
    bake_mat.node_tree.nodes.remove(night_node)
    bpy.data.images.remove(night_img)
    for lo in created_lights:
        bpy.data.objects.remove(lo, do_unlink=True)
    print(f"[stage:habitat] Wrote {night_out}", flush=True)

    manifest = {
        "schema": "permagent.forum.habitat-lightmap.v1",
        "bounds": spec["bounds"],
        "day": day_out.name,
        "night": night_out.name,
        "ao": ao_out.name,
        "hdrScale": hdr_scale,
        "dayIntensity": 0.85,
        "nightIntensity": 1.05,
        "aoIntensity": 0.72,
        "source": {
            "engine": f"Blender {bpy.app.version_string} Cycles ({backend})",
            "resolution": size,
            "giSamples": preset["habitat_gi_samples"],
            "aoSamples": preset["habitat_ao_samples"],
        },
    }
    (lm_dir / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")


def fetch_missing_polyhaven(root: Path) -> None:
    """Download CC0 Poly Haven source textures listed in environment-sources.json with MD5 check."""
    src_json = root / "docs/design/solar-forum/environment-sources.json"
    if not src_json.exists():
        return
    data = json.loads(src_json.read_text())
    for entry in data.get("files", []):
        rel = entry["path"]
        if rel.endswith(".fbx"):
            continue
        dest = root / rel
        if dest.exists():
            continue
        dest.parent.mkdir(parents=True, exist_ok=True)
        print(f"[polyhaven] Downloading {rel}...", flush=True)
        urllib.request.urlretrieve(entry["url"], dest)
        expected_md5 = entry.get("md5")
        if expected_md5:
            actual = hashlib.md5(dest.read_bytes()).hexdigest()
            if actual != expected_md5:
                dest.unlink(missing_ok=True)
                raise RuntimeError(f"MD5 mismatch for {rel}: expected {expected_md5}, got {actual}")


def compress_glb(raw_glb: Path, out_glb: Path, gltf_transform_bin: str) -> None:
    """Apply the exact same JPEG + meshopt compression pipeline as compress-world-glb.mjs."""
    staged = raw_glb.with_suffix(".staged.glb")
    try:
        subprocess.run(
            [gltf_transform_bin, "jpeg", str(raw_glb), str(staged), "--quality", "90"],
            check=True,
        )
        subprocess.run(
            [gltf_transform_bin, "meshopt", str(staged), str(out_glb), "--level", "high", "--quantize-position", "16"],
            check=True,
        )
    finally:
        staged.unlink(missing_ok=True)


def run_edit_uv_op(objects: list[bpy.types.Object], op_fn) -> None:
    """Safely enter Edit Mode across `objects`, select all mesh geometry, run UV op, restore Object Mode."""
    bpy.ops.object.select_all(action="DESELECT")
    for o in objects:
        o.select_set(True)
    bpy.context.view_layer.objects.active = objects[0]
    bpy.ops.object.mode_set(mode="EDIT")
    try:
        bpy.ops.mesh.select_all(action="SELECT")
        op_fn()
    finally:
        bpy.ops.object.mode_set(mode="OBJECT")


def ensure_uv2_slot(
    obj: bpy.types.Object,
    uv2_name: str,
    primary_uv_name: str | None = None,
    strict_slot1: bool = True,
) -> bpy.types.MeshUVLoopLayer:
    """Ensure a clean bake UV layer without destroying named primary UVs or existing GLB channels.

    - When `primary_uv_name` (e.g. `ForumSurfaceUV`) is present, promote it to index 0
      by removing unused default layers rather than dropping `primary_uv_name`.
    - When `strict_slot1=True` (Campus lightmap atlas), place `uv2_name` at index 1 (`TEXCOORD_1`).
    - When `strict_slot1=False` (Crafted GLB props using explicit `ShaderNodeUVMap`), preserve
      all existing UV layers and append/replace only `uv2_name`.
    """
    layers = obj.data.uv_layers
    if primary_uv_name and layers.get(primary_uv_name) is not None:
        for layer in [l for l in list(layers) if l.name != primary_uv_name]:
            layers.remove(layer)
    elif len(layers) == 0:
        layers.new(name="UVMap")
    elif strict_slot1:
        while len(layers) > 1:
            layers.remove(layers[-1])
    else:
        existing = layers.get(uv2_name)
        if existing is not None:
            layers.remove(existing)

    lm_uv = layers.new(name=uv2_name)
    # Keep UV0 as active_render for material sampling; set uv2 as active bake target.
    layers[0].active_render = True
    layers.active = lm_uv
    return lm_uv


def stage_campus(root: Path, spec: dict, out_dir: Path, preset: dict, fetch_ph: bool, gltf_transform_bin: str) -> None:
    """Build or open solar-forum.blend, pack UV2 lightmap atlas, bake sRGB Day/Night GI + AO, export GLB."""
    print("[stage:campus] Baking Solar Forum Campus UV2 lightmaps...", flush=True)
    if fetch_ph:
        fetch_missing_polyhaven(root)
    blend_path = root / "assets/world/forum/solar-forum.blend"
    scratch = out_dir / "_campus_scratch"
    scratch_blend = scratch / "assets" / "solar-forum.blend"
    if not blend_path.exists():
        if scratch_blend.exists():
            print(f"[stage:campus] Reusing existing {scratch_blend}...", flush=True)
            blend_path = scratch_blend
        else:
            build_script = root / "scripts/blender/build_solar_forum.py"
            if not build_script.exists():
                print("[stage:campus] Skipping: neither solar-forum.blend nor build_solar_forum.py present", flush=True)
                return
            print("[stage:campus] Building solar-forum.blend via build_solar_forum.py --blend-only...", flush=True)
            scratch.mkdir(parents=True, exist_ok=True)
            env = dict(os.environ)
            env["FORUM_SCRATCH"] = str(scratch)
            subprocess.run(
                [bpy.app.binary_path, "--background", "--factory-startup", "--python-exit-code", "1", "--python", str(build_script), "--", "--blend-only"],
                env=env,
                check=True,
            )
            blend_path = scratch_blend

    bpy.ops.wm.open_mainfile(filepath=str(blend_path))
    scene = bpy.context.scene
    backend = configure_cycles_gpu(scene)

    # Clear residual preview SUN / AREA lamps saved inside solar-forum.blend so
    # Day GI is not double-lit and Night GI is never contaminated by daylight.
    for light_obj in [o for o in list(scene.objects) if o.type == "LIGHT"]:
        bpy.data.objects.remove(light_obj, do_unlink=True)

    raw_arch = [
        o for o in scene.objects
        if o.type == "MESH" and o.get("forum_architecture") and not o.hide_render and len(o.data.polygons) > 0 and o.data.materials
    ]
    if not raw_arch:
        print("[stage:campus] No forum_architecture meshes found; skipping", flush=True)
        return

    # Batch by first material identically to build_solar_forum.py so runtime
    # material hooks, collision BVH, and mesh-count budgets stay intact.
    # Pre-group before calling join() so removed StructRNA objects are never re-read.
    groups_by_mat: dict[bpy.types.Material, list[bpy.types.Object]] = {}
    for o in raw_arch:
        mat = o.data.materials[0]
        if mat is not None:
            groups_by_mat.setdefault(mat, []).append(o)
    arch_meshes = []
    for mat, group in groups_by_mat.items():
        if not group:
            continue
        bpy.ops.object.select_all(action="DESELECT")
        for o in group:
            o.select_set(True)
        bpy.context.view_layer.objects.active = group[0]
        if len(group) > 1:
            bpy.ops.object.join()
        batched = bpy.context.active_object
        if batched.data.users > 1:
            batched.data = batched.data.copy()
        batched.name = "Forum_" + mat.name.replace(" ", "_")
        arch_meshes.append(batched)

    for o in arch_meshes:
        ensure_uv2_slot(o, "LightmapUV", primary_uv_name="ForumSurfaceUV", strict_slot1=True)

    run_edit_uv_op(
        arch_meshes,
        lambda: bpy.ops.uv.lightmap_pack(
            PREF_CONTEXT="ALL_FACES",
            PREF_PACK_IN_ONE=True,
            PREF_NEW_UVLAYER=False,
            PREF_BOX_DIV=48,
            PREF_MARGIN_DIV=0.12,
        ),
    )
    # Clamp LightmapUV strictly into [0, 1] so gltf-transform quantizes TEXCOORD_1 cleanly.
    for o in arch_meshes:
        lm_uv = o.data.uv_layers.get("LightmapUV")
        if lm_uv is None or len(lm_uv.data) == 0:
            continue
        uvs = np.empty(len(lm_uv.data) * 2, dtype=np.float32)
        lm_uv.data.foreach_get("uv", uvs)
        np.clip(uvs, 0.0, 1.0, out=uvs)
        lm_uv.data.foreach_set("uv", uvs)

    lm_dir = out_dir / "world" / "lightmaps" / "forum"
    lm_dir.mkdir(parents=True, exist_ok=True)
    size = preset["campus_size"]
    scene.cycles.samples = preset["campus_samples"]
    scene.render.bake.margin = 4
    scene.render.bake.use_clear = True

    def select_arch() -> None:
        bpy.ops.object.select_all(action="DESELECT")
        for o in arch_meshes:
            o.select_set(True)
        bpy.context.view_layer.objects.active = arch_meshes[0]

    def bake_atlas(name: str, direct: bool, indirect: bool) -> bpy.types.Image:
        img = bpy.data.images.new(name, width=size, height=size, alpha=False, float_buffer=True)
        temp_nodes = []
        for mat in {m for o in arch_meshes for m in o.data.materials if m and m.use_nodes}:
            temp_nodes.append((mat, attach_bake_image_node(mat, img)))
        scene.render.bake.use_pass_direct = direct
        scene.render.bake.use_pass_indirect = indirect
        scene.render.bake.use_pass_color = False
        select_arch()
        bpy.ops.object.bake(type="DIFFUSE")
        for mat, node in temp_nodes:
            mat.node_tree.nodes.remove(node)
        return img

    # 1. Contact AO (2.8m Cycles AO node with OIDN denoising)
    scene.cycles.samples = preset["campus_ao_samples"]
    select_arch()
    ao_img = bpy.data.images.new("campus_ao", width=size, height=size, alpha=False, float_buffer=True)
    bake_distance_ao(scene, arch_meshes, ao_img, ao_distance=2.8, ao_node_samples=4)
    ao_out = save_ao_image(ao_img, lm_dir / "contact-ao")
    bpy.data.images.remove(ao_img)

    # 2. Day GI (Nishita sky without disc + explicit low sunrise sun, indirect bounce only)
    scene.cycles.samples = preset["campus_samples"]
    build_day_world_nodes(scene.world, spec["sunDirThree"], sun_disc=False)
    bpy.ops.object.light_add(type="SUN", location=(0, 0, 40))
    day_sun = bpy.context.active_object
    sun_bl = three_to_blender(spec["sunDirThree"]).normalized()
    day_sun.rotation_euler = (-sun_bl).to_track_quat("-Z", "Y").to_euler()
    day_sun.data.energy = 3.2
    day_sun.data.color = (1.0, 0.82, 0.62)
    day_img = bake_atlas("campus_day_gi", direct=False, indirect=True)
    day_out = save_srgb_lightmap_image(day_img, lm_dir / "day-gi", exposure_scale=1.5)
    bpy.data.images.remove(day_img)
    bpy.data.objects.remove(day_sun, do_unlink=True)

    # 3. Night GI (moonlit dome + courtyard amber lanterns, direct + indirect bounce)
    build_night_world_nodes(scene.world)
    night_lamps = []
    for loc in [(0, 0, 5), (0, 20, 6), (-17, 0, 4), (17, 0, 4)]:
        bpy.ops.object.light_add(type="POINT", location=loc)
        lo = bpy.context.active_object
        lo.data.energy = 260.0
        lo.data.color = (1.0, 0.62, 0.28)
        lo.data.shadow_soft_size = 1.0
        night_lamps.append(lo)
    night_img = bake_atlas("campus_night_gi", direct=True, indirect=True)
    night_out = save_srgb_lightmap_image(night_img, lm_dir / "night-gi", exposure_scale=1.5)
    bpy.data.images.remove(night_img)
    for lo in night_lamps:
        bpy.data.objects.remove(lo, do_unlink=True)

    # Export with UV0 active (TEXCOORD_0) and LightmapUV at index 1 (TEXCOORD_1).
    for o in arch_meshes:
        o.data.uv_layers.active_index = 0
        o.data.uv_layers[0].active_render = True
    select_arch()

    raw_glb = out_dir / "world" / "solar-forum.raw.glb"
    final_glb = out_dir / "world" / "solar-forum.glb"
    raw_glb.parent.mkdir(parents=True, exist_ok=True)
    bpy.ops.export_scene.gltf(
        filepath=str(raw_glb),
        export_format="GLB",
        export_image_format="JPEG",
        export_jpeg_quality=85,
        use_selection=True,
        export_yup=True,
        export_animations=False,
        export_cameras=False,
        export_lights=False,
    )
    if shutil.which(gltf_transform_bin):
        compress_glb(raw_glb, final_glb, gltf_transform_bin)
        raw_glb.unlink(missing_ok=True)
    else:
        raw_glb.rename(final_glb)

    manifest = {
        "schema": "permagent.forum.campus-lightmap.v1",
        "day": day_out.name,
        "night": night_out.name,
        "ao": ao_out.name,
        "dayIntensity": 1.35,
        "nightIntensity": 1.65,
        "aoIntensity": 0.75,
        "source": {
            "engine": f"Blender {bpy.app.version_string} Cycles ({backend})",
            "resolution": size,
            "samples": preset["campus_samples"],
        },
    }
    (lm_dir / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"[stage:campus] Wrote UV2 GLB ({final_glb.stat().st_size // 1024} KB) + sRGB lightmaps", flush=True)


def stage_crafted(root: Path, out_dir: Path, preset: dict, gltf_transform_bin: str) -> None:
    """Bake crisp Cycles Ambient Occlusion into `garden-crafted/*.glb` occlusionTexture slots."""
    src_dir = root / "ui/command-center/public/world/garden-crafted"
    if not src_dir.exists():
        print("[stage:crafted] No garden-crafted directory found; skipping", flush=True)
        return
    dst_dir = out_dir / "world" / "garden-crafted"
    dst_dir.mkdir(parents=True, exist_ok=True)
    size = preset["crafted_size"]
    for glb in sorted(src_dir.glob("*.glb")):
        if glb.name.startswith("."):
            continue
        print(f"[stage:crafted] Baking Cycles AO for {glb.name}...", flush=True)
        scene = reset_scene()
        configure_cycles_gpu(scene)
        scene.cycles.samples = preset["crafted_samples"]
        bpy.ops.import_scene.gltf(filepath=str(glb))
        meshes = [o for o in scene.objects if o.type == "MESH" and len(o.data.polygons) > 0]
        if not meshes:
            continue
        for o in meshes:
            ensure_uv2_slot(o, "AoUV", strict_slot1=False)
        run_edit_uv_op(
            meshes,
            lambda: bpy.ops.uv.smart_project(angle_limit=math.radians(66.0), island_margin=0.02),
        )

        ao_img = bpy.data.images.new(f"{glb.stem}_ao", width=size, height=size, alpha=False, float_buffer=True)
        scene.render.bake.margin = 4
        scene.render.bake.use_clear = True
        bpy.ops.object.select_all(action="DESELECT")
        for o in meshes:
            o.select_set(True)
        bpy.context.view_layer.objects.active = meshes[0]
        bake_distance_ao(scene, meshes, ao_img, ao_distance=1.2, ao_node_samples=4)

        # Save clamped 8-bit grayscale AO image and reload cleanly for glTF packing.
        ao_png = save_ao_image(ao_img, dst_dir / f"_{glb.stem}_ao", prefer_webp=False)
        bpy.data.images.remove(ao_img)
        packed_ao = bpy.data.images.load(str(ao_png))
        packed_ao.colorspace_settings.name = "Non-Color"
        packed_ao.pack()
        ao_png.unlink(missing_ok=True)

        gltf_group = bpy.data.node_groups.get("glTF Material Output") or bpy.data.node_groups.new(
            "glTF Material Output", "ShaderNodeTree"
        )
        if hasattr(gltf_group, "interface"):
            if not any(item.name == "Occlusion" for item in gltf_group.interface.items_tree):
                gltf_group.interface.new_socket(name="Occlusion", in_out="INPUT", socket_type="NodeSocketFloat")
        elif "Occlusion" not in gltf_group.inputs:
            gltf_group.inputs.new("NodeSocketFloat", "Occlusion")

        mats = {m for o in meshes for m in o.data.materials if m and m.use_nodes}
        for mat in mats:
            nt = mat.node_tree
            ao_node = nt.nodes.new("ShaderNodeTexImage")
            ao_node.image = packed_ao
            uv_node = nt.nodes.new("ShaderNodeUVMap")
            uv_node.uv_map = "AoUV"
            nt.links.new(uv_node.outputs["UV"], ao_node.inputs["Vector"])
            grp = nt.nodes.new("ShaderNodeGroup")
            grp.node_tree = gltf_group
            nt.links.new(ao_node.outputs["Color"], grp.inputs["Occlusion"])

        for o in meshes:
            o.data.uv_layers.active_index = 0
            o.data.uv_layers[0].active_render = True

        raw_out = dst_dir / f"{glb.stem}.raw.glb"
        final_out = dst_dir / glb.name
        bpy.ops.export_scene.gltf(
            filepath=str(raw_out),
            export_format="GLB",
            export_image_format="JPEG",
            export_jpeg_quality=88,
            export_yup=True,
            export_animations=False,
        )
        if shutil.which(gltf_transform_bin):
            # Re-encode textures only (no position quantization) on crafted props so
            # sub-millimeter collider containment checks stay exact.
            subprocess.run(
                [gltf_transform_bin, "jpeg", str(raw_out), str(final_out), "--quality", "88"],
                check=True,
            )
            raw_out.unlink(missing_ok=True)
        else:
            raw_out.rename(final_out)


def stage_preview(out_dir: Path) -> None:
    """Stitch all baked previews and lightmaps into one contact sheet for Colab."""
    try:
        from PIL import Image as PilImage, ImageDraw
    except ImportError:
        print("[stage:preview] Pillow unavailable; skipping contact sheet", flush=True)
        return

    candidates = [
        ("HDR Sky — Day", out_dir / "previews/hdr-day.png"),
        ("HDR Sky — Night", out_dir / "previews/hdr-night.png"),
        ("Habitat Day GI", out_dir / "world/lightmaps/habitat/day-gi.webp"),
        ("Habitat Night GI", out_dir / "world/lightmaps/habitat/night-gi.webp"),
        ("Habitat Contact AO", out_dir / "world/lightmaps/habitat/contact-ao.webp"),
        ("Campus Contact AO", out_dir / "world/lightmaps/forum/contact-ao.webp"),
    ]
    tiles = []
    for label, path in candidates:
        if not path.exists():
            png_alt = path.with_suffix(".png")
            if png_alt.exists():
                path = png_alt
            else:
                continue
        im = PilImage.open(path).convert("RGB")
        im.thumbnail((640, 480))
        tiles.append((label, im))
    if not tiles:
        return
    cols = 2
    rows = math.ceil(len(tiles) / cols)
    cell_w, cell_h = 660, 520
    sheet = PilImage.new("RGB", (cols * cell_w, rows * cell_h), (16, 20, 28))
    draw = ImageDraw.Draw(sheet)
    for idx, (label, im) in enumerate(tiles):
        r, c = divmod(idx, cols)
        x0, y0 = c * cell_w + 10, r * cell_h + 30
        draw.text((x0, y0 - 22), label, fill=(230, 236, 245))
        sheet.paste(im, (x0, y0))
    dest = out_dir / "previews/contact-sheet.png"
    dest.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(dest, format="PNG")
    print(f"[stage:preview] Wrote {dest}", flush=True)


def main() -> None:
    args = parse_args()
    preset = PRESETS[args.preset]
    stages = [s.strip() for s in args.stages.split(",") if s.strip()]
    args.out.mkdir(parents=True, exist_ok=True)

    spec_path = args.root / "assets/world/forum/habitat-bake-scene.json"
    if not spec_path.exists():
        raise FileNotFoundError(
            f"Missing {spec_path}; run `node scripts/world/export-habitat-bake-scene.mjs` first"
        )
    spec = json.loads(spec_path.read_text())

    if "hdr" in stages:
        stage_hdr(spec, args.out, preset)
    if "habitat" in stages:
        stage_habitat(spec, args.out, preset)
    if "campus" in stages:
        stage_campus(args.root, spec, args.out, preset, args.fetch_polyhaven, args.gltf_transform)
    if "crafted" in stages:
        stage_crafted(args.root, args.out, preset, args.gltf_transform)
    if "preview" in stages:
        stage_preview(args.out)

    print("[bake_aaa_world] ALL REQUESTED STAGES COMPLETE", flush=True)


if __name__ == "__main__":
    main()
