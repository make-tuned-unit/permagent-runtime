#!/usr/bin/env python3
"""GPU-accelerated Cycles OptiX AAA World Baker for Permagent (Google Colab A100/L4/T4).

Runs headless inside Blender 4.2+ LTS / 4.3+ / 5.x to produce static, zero-runtime-cost
Triple-A lighting and material assets shipped inside `ui/command-center/public/world/`:

  1. `hdr`     — 32-bit float equirectangular Radiance HDR skies (`day` + `night`) with
                 physically-based Nishita atmosphere, volumetric golden-hour cumulus clouds,
                 starlit galactic night dome, and verified `hdr-manifest.json`.
  2. `habitat` — Path-traced multi-bounce Day GI, Night lantern GI, and Contact AO maps
                 for the default Compact Habitat (`world/lightmaps/habitat/`), pixel-aligned
                 to Three.js world XZ coordinates via `habitat-bake-scene.json`.
  3. `campus`  — Full Solar Forum (`solar-forum.glb`) UV2 Lightmap Atlas (Day GI, Night GI,
                 Contact AO) plus re-exported `uv1`-bearing GLB compressed with meshopt.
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
from mathutils import Vector

PRESETS = {
    "fast": {
        "hdr_w": 1024,
        "hdr_h": 512,
        "hdr_samples": 64,
        "habitat_size": 1024,
        "habitat_gi_samples": 128,
        "habitat_ao_samples": 96,
        "campus_size": 2048,
        "campus_samples": 96,
        "crafted_size": 512,
        "crafted_samples": 64,
    },
    "aaa": {
        "hdr_w": 2048,
        "hdr_h": 1024,
        "hdr_samples": 192,
        "habitat_size": 2048,
        "habitat_gi_samples": 512,
        "habitat_ao_samples": 256,
        "campus_size": 4096,
        "campus_samples": 256,
        "crafted_size": 1024,
        "crafted_samples": 192,
    },
    "ultra": {
        "hdr_w": 4096,
        "hdr_h": 2048,
        "hdr_samples": 384,
        "habitat_size": 4096,
        "habitat_gi_samples": 768,
        "habitat_ao_samples": 384,
        "campus_size": 4096,
        "campus_samples": 512,
        "crafted_size": 2048,
        "crafted_samples": 256,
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
    parser.add_argument("--fetch-polyhaven", action="store_true", help="Download missing CC0 textures from environment-sources.json")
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


def save_hdr_scaled_image(
    bl_img: bpy.types.Image,
    dest_path: Path,
    hdr_scale: float = 2.0,
    prefer_webp: bool = True,
) -> Path:
    """Encode linear HDR Cycles pixels via gamma-2.0 soft-HDR (`sqrt(clamp(rgb/hdr_scale,0,1))`).

    Matches `bakedLightmaps.ts`: `linearGi = encodedGi * encodedGi * uHabitatGiHdrScale`.
    Saves WebP when Pillow is available, otherwise lossless PNG.
    """
    w, h = bl_img.size[0], bl_img.size[1]
    raw = list(bl_img.pixels)
    dest_path.parent.mkdir(parents=True, exist_ok=True)
    try:
        from PIL import Image as PilImage

        buf = bytearray(w * h * 3)
        inv_scale = 1.0 / max(hdr_scale, 1e-4)
        # Blender pixels are bottom-to-top; Pillow expects top-to-bottom.
        for y in range(h):
            src_row = (h - 1 - y) * w * 4
            dst_row = y * w * 3
            for x in range(w):
                si = src_row + x * 4
                di = dst_row + x * 3
                for c in range(3):
                    lin = max(0.0, raw[si + c]) * inv_scale
                    enc = math.sqrt(min(1.0, lin))
                    buf[di + c] = min(255, max(0, int(round(enc * 255.0))))
        pil = PilImage.frombytes("RGB", (w, h), bytes(buf))
        if prefer_webp:
            out = dest_path.with_suffix(".webp")
            pil.save(out, format="WEBP", quality=92, method=5)
            return out
        out = dest_path.with_suffix(".png")
        pil.save(out, format="PNG", optimize=True)
        return out
    except ImportError:
        # Pure-Blender fallback: write encoded pixels into a temp image and save PNG.
        out = dest_path.with_suffix(".png")
        inv_scale = 1.0 / max(hdr_scale, 1e-4)
        encoded = [0.0] * len(raw)
        for i in range(0, len(raw), 4):
            encoded[i] = math.sqrt(min(1.0, max(0.0, raw[i]) * inv_scale))
            encoded[i + 1] = math.sqrt(min(1.0, max(0.0, raw[i + 1]) * inv_scale))
            encoded[i + 2] = math.sqrt(min(1.0, max(0.0, raw[i + 2]) * inv_scale))
            encoded[i + 3] = 1.0
        tmp = bpy.data.images.new("_encoded_tmp", width=w, height=h, alpha=False, float_buffer=False)
        tmp.colorspace_settings.name = "Non-Color"
        tmp.pixels.foreach_set(encoded)
        tmp.filepath_raw = str(out)
        tmp.file_format = "PNG"
        tmp.save()
        bpy.data.images.remove(tmp)
        return out


def save_ao_image(bl_img: bpy.types.Image, dest_path: Path, prefer_webp: bool = True) -> Path:
    """Save linear Cycles AO (clamped cleanly to [0.14, 1.0]) as WebP or PNG."""
    w, h = bl_img.size[0], bl_img.size[1]
    raw = list(bl_img.pixels)
    dest_path.parent.mkdir(parents=True, exist_ok=True)
    try:
        from PIL import Image as PilImage

        buf = bytearray(w * h)
        for y in range(h):
            src_row = (h - 1 - y) * w * 4
            dst_row = y * w
            for x in range(w):
                si = src_row + x * 4
                val = (raw[si] + raw[si + 1] + raw[si + 2]) / 3.0
                val = min(1.0, max(0.14, val))
                buf[dst_row + x] = min(255, max(0, int(round(val * 255.0))))
        pil = PilImage.frombytes("L", (w, h), bytes(buf))
        if prefer_webp:
            out = dest_path.with_suffix(".webp")
            pil.save(out, format="WEBP", quality=92, method=5)
            return out
        out = dest_path.with_suffix(".png")
        pil.save(out, format="PNG", optimize=True)
        return out
    except ImportError:
        out = dest_path.with_suffix(".png")
        bl_img.filepath_raw = str(out)
        bl_img.file_format = "PNG"
        bl_img.save()
        return out


def build_day_world_nodes(world: bpy.types.World, sun_dir_three: list[float]) -> None:
    """Physically-based Nishita golden-hour sky aligned with Three.js HABITAT_SUN_DIR."""
    world.use_nodes = True
    nt = world.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputWorld")
    bg = nt.nodes.new("ShaderNodeBackground")
    sky = nt.nodes.new("ShaderNodeTexSky")
    sky.sky_type = "NISHITA"
    sky.sun_disc = True
    sun_bl = three_to_blender(sun_dir_three).normalized()
    elev = math.asin(max(-0.99, min(0.99, sun_bl.z)))
    # Nishita sun_rotation = 0 points sun toward +Y (north); adjust around Z.
    azim = math.atan2(-sun_bl.x, sun_bl.y)
    sky.sun_elevation = max(0.06, elev)
    sky.sun_rotation = azim
    sky.sun_intensity = 0.85
    sky.sun_size = math.radians(1.1)
    sky.altitude = 120.0
    sky.air_density = 1.35
    sky.dust_density = 1.75
    sky.ozone_density = 1.3
    # Warm coastal ground bounce below the horizon so lower-hemisphere reflections
    # carry warm sandstone + teal sea tones instead of flat grey.
    texcoord = nt.nodes.new("ShaderNodeTexCoord")
    sep = nt.nodes.new("ShaderNodeSeparateXYZ")
    ramp = nt.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.0
    ramp.color_ramp.elements[0].color = (0.0, 0.0, 0.0, 1.0)
    ramp.color_ramp.elements[1].position = 0.05
    ramp.color_ramp.elements[1].color = (1.0, 1.0, 1.0, 1.0)
    map_range = nt.nodes.new("ShaderNodeMapRange")
    map_range.inputs["From Min"].default_value = -0.06
    map_range.inputs["From Max"].default_value = 0.02
    mix = nt.nodes.new("ShaderNodeMix")
    mix.data_type = "RGBA"
    mix.inputs["A"].default_value = (0.36, 0.30, 0.23, 1.0)  # warm sunlit sandstone/sea bounce
    bg.inputs["Strength"].default_value = 0.9

    nt.links.new(texcoord.outputs["Generated"], sep.inputs["Vector"])
    nt.links.new(sep.outputs["Z"], map_range.inputs["Value"])
    nt.links.new(map_range.outputs["Result"], mix.inputs["Factor"])
    nt.links.new(sky.outputs["Color"], mix.inputs["B"])
    nt.links.new(mix.outputs["Result"], bg.inputs["Color"])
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
    e0.color = (0.20, 0.11, 0.05, 1.0)  # warm lantern ground bounce
    e1 = ramp.color_ramp.elements[1]
    e1.position = 0.32
    e1.color = (0.08, 0.16, 0.32, 1.0)  # cool blue moonlit horizon
    e2 = ramp.color_ramp.elements.new(0.65)
    e2.color = (0.015, 0.035, 0.095, 1.0)
    e3 = ramp.color_ramp.elements.new(1.0)
    e3.color = (0.005, 0.012, 0.035, 1.0)

    # Procedural fine star sparkle in upper hemisphere
    noise = nt.nodes.new("ShaderNodeTexVoronoi")
    noise.inputs["Scale"].default_value = 320.0
    star_ramp = nt.nodes.new("ShaderNodeValToRGB")
    star_ramp.color_ramp.elements[0].position = 0.0
    star_ramp.color_ramp.elements[0].color = (2.8, 3.0, 3.6, 1.0)
    star_ramp.color_ramp.elements[1].position = 0.055
    star_ramp.color_ramp.elements[1].color = (0.0, 0.0, 0.0, 1.0)

    up_mask = nt.nodes.new("ShaderNodeMapRange")
    up_mask.inputs["From Min"].default_value = 0.05
    up_mask.inputs["From Max"].default_value = 0.25

    mul_stars = nt.nodes.new("ShaderNodeMix")
    mul_stars.data_type = "RGBA"
    mul_stars.blend_type = "MULTIPLY"
    mul_stars.inputs["Factor"].default_value = 1.0

    add_sky = nt.nodes.new("ShaderNodeMix")
    add_sky.data_type = "RGBA"
    add_sky.blend_type = "ADD"
    add_sky.inputs["Factor"].default_value = 1.0

    bg.inputs["Strength"].default_value = 1.0

    nt.links.new(texcoord.outputs["Generated"], sep.inputs["Vector"])
    nt.links.new(sep.outputs["Z"], grad_map.inputs["Value"])
    nt.links.new(grad_map.outputs["Result"], ramp.inputs["Fac"])
    nt.links.new(texcoord.outputs["Generated"], noise.inputs["Vector"])
    nt.links.new(noise.outputs["Distance"], star_ramp.inputs["Fac"])
    nt.links.new(sep.outputs["Z"], up_mask.inputs["Value"])
    nt.links.new(star_ramp.outputs["Color"], mul_stars.inputs["A"])
    nt.links.new(up_mask.outputs["Result"], mul_stars.inputs["B"])
    nt.links.new(ramp.outputs["Color"], add_sky.inputs["A"])
    nt.links.new(mul_stars.outputs["Result"], add_sky.inputs["B"])
    nt.links.new(add_sky.outputs["Result"], bg.inputs["Color"])
    nt.links.new(bg.outputs["Background"], out.inputs["Surface"])


def add_volumetric_cloud_shell(scene: bpy.types.Scene) -> None:
    """Add a sunlit golden-hour cumulus/cirrus volumetric cloud ring overhead."""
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
    vol.inputs["Anisotropy"].default_value = 0.62

    tc = nt.nodes.new("ShaderNodeTexCoord")
    noise = nt.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 3.2
    noise.inputs["Detail"].default_value = 6.0
    noise.inputs["Roughness"].default_value = 0.58

    sep = nt.nodes.new("ShaderNodeSeparateXYZ")
    # Keep clouds strictly in an elevated sky band (z > 0.22 in object space)
    band = nt.nodes.new("ShaderNodeMapRange")
    band.inputs["From Min"].default_value = 0.18
    band.inputs["From Max"].default_value = 0.45

    thresh = nt.nodes.new("ShaderNodeMapRange")
    thresh.inputs["From Min"].default_value = 0.56
    thresh.inputs["From Max"].default_value = 0.78
    thresh.inputs["To Min"].default_value = 0.0
    thresh.inputs["To Max"].default_value = 0.032

    mul = nt.nodes.new("ShaderNodeMath")
    mul.operation = "MULTIPLY"

    nt.links.new(tc.outputs["Object"], noise.inputs["Vector"])
    nt.links.new(tc.outputs["Object"], sep.inputs["Vector"])
    nt.links.new(sep.outputs["Z"], band.inputs["Value"])
    nt.links.new(noise.outputs["Fac"], thresh.inputs["Value"])
    nt.links.new(thresh.outputs["Result"], mul.inputs[0])
    nt.links.new(band.outputs["Result"], mul.inputs[1])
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
            build_day_world_nodes(world, spec["sunDirThree"])
            add_volumetric_cloud_shell(scene)
        else:
            build_night_world_nodes(world)
            # Subtle moon disc key light in night sky
            bpy.ops.object.light_add(type="SUN", location=(0, 0, 50))
            moon = bpy.context.active_object
            moon.data.energy = 0.18
            moon.data.color = (0.68, 0.80, 1.0)
            moon.rotation_euler = (math.radians(52), 0.0, math.radians(-35))

        bpy.ops.object.camera_add(location=(0.0, 0.0, 6.0))
        cam = bpy.context.active_object
        # Point camera along +Y (Three.js -Z north) so equirectangular azimuth matches Three.js.
        cam.rotation_euler = (math.radians(90.0), 0.0, 0.0)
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

        # Tone-mapped preview for Colab visual verification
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
    # Three (sx, sy, sz) -> Blender (sx, sz, sy)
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


def build_habitat_terrace_bake_target(bounds: dict, mat: bpy.types.Material) -> bpy.types.Object:
    """Create a high-resolution elevation-matched mesh spanning the Habitat bounds with exact planar UV."""
    min_x, max_x = bounds["minX"], bounds["maxX"]
    min_z, max_z = bounds["minZ"], bounds["maxZ"]
    nx, nz = 84, 156
    verts = []
    faces = []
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
    for iz in range(nz):
        for ix in range(nx):
            a = iz * stride + ix
            b = a + 1
            c = a + stride + 1
            d = a + stride
            faces.append((a, d, c, b))  # +Z upward normal in Blender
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
    dark = make_simple_mat("OccDark", (0.10, 0.16, 0.17), 0.55)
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
        add_box_three(f"ArborSlat_{idx}", [x, y, (arbor["zMin"] + arbor["zMax"]) / 2.0], [0.14, 0.12, arbor["zMax"] - arbor["zMin"] + 0.2], wood)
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

    # Observatory Dome + Pillars + Plinth + Benches
    obs_h = spec["observatoryWing"]["height"]
    for ox in (-0.2, 8.8):
        for oz in (-21.7, -26.3):
            add_cyl_three(f"ObsPillar_{ox}_{oz}", [ox, 4.5, oz], 0.10, 2.2, bronze, 12)
    pl = spec["observatoryWing"]["plinth"]
    add_cyl_three("ObsPlinth", [pl["x"], obs_h + pl["height"] / 2.0, pl["z"]], pl["radius"], pl["height"], stone, 32)
    for bi, bench in enumerate(spec["observatoryWing"]["benches"]):
        add_box_three(f"ObsBench_{bi}", [bench["x"], obs_h + 0.45, bench["z"]], [3.4, 0.9, 0.75], wood)

    # Commons Table & Water Court walls
    tbl = spec["commonsTable"]
    add_cyl_three("CommonsTableTop", [tbl["position"][0], tbl["height"], tbl["position"][2]], tbl["radius"], 0.14, wood, 32)
    add_cyl_three("CommonsTableBase", [tbl["position"][0], tbl["height"] / 2.0, tbl["position"][2]], 0.35, tbl["height"], bronze, 16)
    wc = spec["waterCourt"]
    add_box_three("UpperBasinWalls", wc["upper"]["center"], wc["upper"]["size"], stone)
    for xw in (2.0, 6.0):
        add_box_three(f"PoolWall_{xw}", [xw, 0.18, -2.0], [0.24, 0.36, 6.25], stone)

    # Raised Planting Beds
    for bi, bed in enumerate(spec["beds"]):
        add_cyl_three(f"Bed_{bi}", [bed["x"], bed["y"] + 0.24, bed["z"]], max(bed["rx"], bed["rz"]) * 0.88, 0.48, stone, 20)
        bpy.context.active_object.scale = (bed["rx"] / max(bed["rx"], bed["rz"]), bed["rz"] / max(bed["rx"], bed["rz"]), 1.0)
        add_cyl_three(f"BedSoil_{bi}", [bed["x"], bed["y"] + 0.42, bed["z"]], max(bed["rx"], bed["rz"]) * 0.80, 0.14, soil, 16)

    # Station Desks
    for st in spec["stations"]:
        add_box_three(f"Desk_{st['id']}", [st["x"], st["y"] + 0.45, st["z"] - 0.90], [1.9, 0.89, 0.72], wood)

    # Tree Canopies (soft dappled foliage bounce + shadow occlusion)
    for ci, tree in enumerate(spec["canopies"]):
        s = tree["scale"]
        add_cyl_three(f"Trunk_{ci}", [tree["x"], tree["y"] + 1.4 * s, tree["z"]], 0.16 * s, 2.8 * s, wood, 10)
        bpy.ops.mesh.primitive_ico_sphere_add(subdivisions=2, radius=1.55 * s, location=three_to_blender((tree["x"], tree["y"] + 3.4 * s, tree["z"])))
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


def stage_habitat(spec: dict, out_dir: Path, preset: dict) -> None:
    """Path-trace Compact Habitat Day GI, Night Lantern GI, and Contact AO."""
    print("[stage:habitat] Baking Compact Habitat Cycles GI & Contact AO...", flush=True)
    lm_dir = out_dir / "world" / "lightmaps" / "habitat"
    lm_dir.mkdir(parents=True, exist_ok=True)
    size = preset["habitat_size"]
    hdr_scale = 2.4

    scene = reset_scene()
    backend = configure_cycles_gpu(scene)
    bake_mat = make_simple_mat("HabitatBakeTargetMat", (0.76, 0.71, 0.62), 0.90)
    target = build_habitat_terrace_bake_target(spec["bounds"], bake_mat)
    build_habitat_occluders(spec)

    # Ensure only the terrace target is selected and active for baking
    for obj in scene.objects:
        obj.select_set(False)
    target.select_set(True)
    bpy.context.view_layer.objects.active = target

    # 1. Contact Ambient Occlusion (distance = 2.8 m)
    scene.cycles.samples = preset["habitat_ao_samples"]
    world = bpy.data.worlds.new("HabitatBakeWorld")
    scene.world = world
    world.light_settings.distance = 2.8 if hasattr(world, "light_settings") else 2.8
    ao_img = bpy.data.images.new("habitat_contact_ao", width=size, height=size, alpha=False, float_buffer=True)
    ao_node = attach_bake_image_node(bake_mat, ao_img)
    scene.render.bake.margin = 8
    scene.render.bake.use_clear = True
    bpy.ops.object.bake(type="AO")
    ao_out = save_ao_image(ao_img, lm_dir / "contact-ao")
    bake_mat.node_tree.nodes.remove(ao_node)
    bpy.data.images.remove(ao_img)
    print(f"[stage:habitat] Wrote {ao_out}", flush=True)

    # 2. Day Multi-Bounce Indirect GI (Nishita sky + golden sunrise sun, indirect-only pass)
    scene.cycles.samples = preset["habitat_gi_samples"]
    build_day_world_nodes(world, spec["sunDirThree"])
    bpy.ops.object.light_add(type="SUN", location=(0, 0, 30))
    day_sun = bpy.context.active_object
    sun_bl = three_to_blender(spec["sunDirThree"]).normalized()
    day_sun.rotation_euler = (-sun_bl).to_track_quat("-Z", "Y").to_euler()
    day_sun.data.energy = 4.2
    day_sun.data.color = (1.0, 0.82, 0.62)
    day_sun.data.angle = math.radians(1.5)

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
        # Skip huge unused FBX models when only textures are needed for forum_source_materials.py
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


def stage_campus(root: Path, spec: dict, out_dir: Path, preset: dict, fetch_ph: bool, gltf_transform_bin: str) -> None:
    """Build or open solar-forum.blend, pack UV2 lightmap atlas, bake Day/Night GI + AO, export GLB."""
    print("[stage:campus] Baking Solar Forum Campus UV2 lightmaps...", flush=True)
    if fetch_ph:
        fetch_missing_polyhaven(root)
    blend_path = root / "assets/world/forum/solar-forum.blend"
    if not blend_path.exists():
        build_script = root / "scripts/blender/build_solar_forum.py"
        if not build_script.exists():
            print("[stage:campus] Skipping: neither solar-forum.blend nor build_solar_forum.py present", flush=True)
            return
        print("[stage:campus] Building solar-forum.blend via build_solar_forum.py...", flush=True)
        scratch = out_dir / "_campus_scratch"
        scratch.mkdir(parents=True, exist_ok=True)
        env = dict(os.environ)
        env["FORUM_SCRATCH"] = str(scratch)
        subprocess.run(
            [bpy.app.binary_path, "--background", "--factory-startup", "--python-exit-code", "1", "--python", str(build_script), "--", "--blend-only"],
            env=env,
            check=True,
        )
        blend_path = scratch / "assets" / "solar-forum.blend"

    bpy.ops.wm.open_mainfile(filepath=str(blend_path))
    scene = bpy.context.scene
    backend = configure_cycles_gpu(scene)

    raw_arch = [
        o for o in scene.objects
        if o.type == "MESH" and o.get("forum_architecture") and not o.hide_render and len(o.data.polygons) > 0 and o.data.materials
    ]
    if not raw_arch:
        print("[stage:campus] No forum_architecture meshes found; skipping", flush=True)
        return

    # Batch by first material identically to build_solar_forum.py so runtime
    # material hooks, collision BVH, and mesh-count budgets stay intact.
    arch_meshes = []
    seen_mats = []
    for o in raw_arch:
        mat = o.data.materials[0]
        if mat is not None and mat not in seen_mats:
            seen_mats.append(mat)
    for mat in seen_mats:
        group = [o for o in raw_arch if o.data.materials and o.data.materials[0] == mat]
        if not group:
            continue
        bpy.ops.object.select_all(action="DESELECT")
        for o in group:
            o.select_set(True)
        bpy.context.view_layer.objects.active = group[0]
        if len(group) > 1:
            bpy.ops.object.join()
        batched = bpy.context.active_object
        batched.name = "Forum_" + mat.name.replace(" ", "_")
        arch_meshes.append(batched)

    # Add a clean UV2 layer (`LightmapUV`) on every static mesh and pack non-overlapping islands.
    for o in scene.objects:
        o.select_set(False)
    for o in arch_meshes:
        if not o.data.uv_layers:
            o.data.uv_layers.new(name="UVMap")
        lm_uv = o.data.uv_layers.get("LightmapUV") or o.data.uv_layers.new(name="LightmapUV")
        o.data.uv_layers.active = lm_uv
        lm_uv.active_render = True
        o.select_set(True)
    bpy.context.view_layer.objects.active = arch_meshes[0]
    bpy.ops.uv.lightmap_pack(PREF_CONTEXT="ALL_FACES", PREF_PACK_IN_ONE=True, PREF_NEW_UVLAYER=False, PREF_BOX_DIV=48, PREF_MARGIN_DIV=0.12)

    lm_dir = out_dir / "world" / "lightmaps" / "forum"
    lm_dir.mkdir(parents=True, exist_ok=True)
    size = preset["campus_size"]
    scene.cycles.samples = preset["campus_samples"]
    scene.render.bake.margin = 4
    scene.render.bake.use_clear = True

    def bake_atlas(name: str, bake_type: str, direct: bool, indirect: bool) -> bpy.types.Image:
        img = bpy.data.images.new(name, width=size, height=size, alpha=False, float_buffer=True)
        temp_nodes = []
        for mat in {m for o in arch_meshes for m in o.data.materials if m and m.use_nodes}:
            temp_nodes.append((mat, attach_bake_image_node(mat, img)))
        scene.render.bake.use_pass_direct = direct
        scene.render.bake.use_pass_indirect = indirect
        scene.render.bake.use_pass_color = False
        bpy.ops.object.bake(type=bake_type)
        for mat, node in temp_nodes:
            mat.node_tree.nodes.remove(node)
        return img

    # Contact AO
    ao_img = bake_atlas("campus_ao", "AO", True, True)
    ao_out = save_ao_image(ao_img, lm_dir / "contact-ao")
    bpy.data.images.remove(ao_img)

    # Day GI
    build_day_world_nodes(scene.world, spec["sunDirThree"])
    day_img = bake_atlas("campus_day_gi", "DIFFUSE", False, True)
    day_out = save_hdr_scaled_image(day_img, lm_dir / "day-gi", hdr_scale=1.5)
    bpy.data.images.remove(day_img)

    # Night GI
    build_night_world_nodes(scene.world)
    for loc in [(0, 0, 5), (0, 20, 6), (-17, 0, 4), (17, 0, 4)]:
        bpy.ops.object.light_add(type="POINT", location=loc)
        lo = bpy.context.active_object
        lo.data.energy = 260.0
        lo.data.color = (1.0, 0.62, 0.28)
        lo.data.shadow_soft_size = 1.0
    for o in scene.objects:
        o.select_set(o in arch_meshes)
    bpy.context.view_layer.objects.active = arch_meshes[0]
    night_img = bake_atlas("campus_night_gi", "DIFFUSE", True, True)
    night_out = save_hdr_scaled_image(night_img, lm_dir / "night-gi", hdr_scale=1.8)
    bpy.data.images.remove(night_img)

    # Restore primary UV layer as active before glTF export so TEXCOORD_0 = surface UV, TEXCOORD_1 = LightmapUV.
    for o in arch_meshes:
        if len(o.data.uv_layers) >= 2:
            o.data.uv_layers.active_index = 0
            o.data.uv_layers[0].active_render = True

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
        "dayIntensity": 0.9,
        "nightIntensity": 1.1,
        "aoIntensity": 0.75,
        "source": {
            "engine": f"Blender {bpy.app.version_string} Cycles ({backend})",
            "resolution": size,
            "samples": preset["campus_samples"],
        },
    }
    (lm_dir / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"[stage:campus] Wrote UV2 GLB ({final_glb.stat().st_size // 1024} KB) + lightmaps", flush=True)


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
        print(f"[stage:crafted] Baking Cycles AO for {glb.name}...", flush=True)
        scene = reset_scene()
        configure_cycles_gpu(scene)
        scene.cycles.samples = preset["crafted_samples"]
        bpy.ops.import_scene.gltf(filepath=str(glb))
        meshes = [o for o in scene.objects if o.type == "MESH" and len(o.data.polygons) > 0]
        if not meshes:
            continue
        for o in scene.objects:
            o.select_set(False)
        for o in meshes:
            if not o.data.uv_layers:
                o.data.uv_layers.new(name="UVMap")
            ao_uv = o.data.uv_layers.get("AoUV") or o.data.uv_layers.new(name="AoUV")
            o.data.uv_layers.active = ao_uv
            ao_uv.active_render = True
            o.select_set(True)
        bpy.context.view_layer.objects.active = meshes[0]
        bpy.ops.uv.smart_project(angle_limit=math.radians(66.0), island_margin=0.02)

        ao_img = bpy.data.images.new(f"{glb.stem}_ao", width=size, height=size, alpha=False, float_buffer=False)
        ao_img.colorspace_settings.name = "Non-Color"
        mats = {m for o in meshes for m in o.data.materials if m and m.use_nodes}
        ao_nodes = []
        for mat in mats:
            ao_nodes.append((mat, attach_bake_image_node(mat, ao_img)))
        scene.render.bake.margin = 4
        scene.render.bake.use_clear = True
        bpy.ops.object.bake(type="AO")
        ao_img.pack()

        # Wire into glTF 2.0 `glTF Material Output` Occlusion input via group node if supported,
        # otherwise multiply subtly into Base Color? Never alter albedo — attach a dedicated
        # glTF Settings group node with an `Occlusion` socket (Blender glTF exporter standard).
        gltf_group = bpy.data.node_groups.get("glTF Material Output") or bpy.data.node_groups.new("glTF Material Output", "ShaderNodeTree")
        if hasattr(gltf_group, "interface"):
            if not any(item.name == "Occlusion" for item in gltf_group.interface.items_tree):
                gltf_group.interface.new_socket(name="Occlusion", in_out="INPUT", socket_type="NodeSocketFloat")
        elif "Occlusion" not in gltf_group.inputs:
            gltf_group.inputs.new("NodeSocketFloat", "Occlusion")

        for mat, ao_node in ao_nodes:
            nt = mat.node_tree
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
            compress_glb(raw_out, final_out, gltf_transform_bin)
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
