"""Review renders for the agents kit v4 (Eevee under the spec 4.2 portrait rig) and the silhouette test (spec 8.2).

    Blender -b --factory-startup -P render_review_v4.py -- [--agents henry,librarian,strix,polybot]
        [--views turn0,turn35,turn90,turn180,bust,full] [--out DIR] [--samples 24] [--px 1024] [--sil] [--no-stills]

Stills (per agent, in `review/`): `<id>-turn0|turn35|turn90|turn180.png` (neutral pose), `<id>-bust.png` and
`<id>-full.png` (rest pose from the sheet, head yaw +0.12 toward the camera, optic at the 0.75 portrait intensity),
and `<id>-sheet.png`, a contact sheet of the six. Each agent is built in a fresh scene through `build_scene`, so the
renders always show what the exporter writes. The optic glyph is a render-only stand-in: an emission texture on the
faceplate glass, rasterised from the same shape parameters the shader will use (the real shader is slice C3).

`--sil` renders flat black silhouettes (Workbench, orthographic-like long lens) front / three-quarter / side at an
Overview-like size, downsamples them to 24 and 64 px tall, and writes pairwise IoU (feet aligned, one common scale)
for the agents plus the bare chassis as a baseline: `review/silhouettes.json` and silhouette sheets.
Heavy: run under the machine mutex.
"""
import json
import math
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import bpy                                   # noqa: E402
import numpy as np                           # noqa: E402
from mathutils import Euler, Matrix, Vector  # noqa: E402

import build_agents_v4 as build              # noqa: E402
import geom_v4 as g                          # noqa: E402
import palette_v4 as pal                     # noqa: E402

KIT_DIR = HERE.parent
rad = math.radians

# Rest poses from the spec 3 sheets: armX [L, R] (x < 0 swings forward), armZ [L, R] (+ outward), head pitch (+ looks
# down), head roll (+ toward the agent's right = -x). The `Arm.L` pivot is at -x.
REST = {
    'henry': dict(armX=(0.25, 0.25), armZ=(-0.06, -0.06), pitch=-0.02, roll=0.0),
    'librarian': dict(armX=(-0.45, -0.40), armZ=(-0.18, -0.18), pitch=0.06, roll=0.0),
    'strix': dict(armX=(-0.25, 0.0), armZ=(0.0, 0.0), pitch=0.0, roll=0.0),
    'polybot': dict(armX=(0.0, 0.0), armZ=(0.0, 0.0), pitch=0.0, roll=0.0),
}
REST.update({
    'reader': dict(armX=(-0.35, -0.05), armZ=(0.0, 0.0), pitch=0.03, roll=0.06),
    'watcher': dict(armX=(0.05, -0.10), armZ=(0.0, 0.0), pitch=-0.03, roll=0.0),
    'steward': dict(armX=(-0.12, -0.12), armZ=(0.08, 0.08), pitch=0.0, roll=0.0),
    'financier': dict(armX=(0.0, -0.18), armZ=(-0.05, 0.0), pitch=0.02, roll=0.0),
    'forecaster': dict(armX=(-0.10, -0.30), armZ=(0.0, 0.0), pitch=-0.05, roll=0.0),
    'council': dict(armX=(-0.38, -0.38), armZ=(-0.16, -0.16), pitch=0.0, roll=0.0),
    'picker': dict(armX=(-0.55, -0.10), armZ=(0.0, 0.0), pitch=0.06, roll=-0.04),
    'growth_measurement': dict(armX=(-0.05, -0.32), armZ=(0.0, 0.10), pitch=0.0, roll=0.0),
})
BONE_PARENT = {'Loupe': 'Head', 'Diptych': 'Arm.L'}
# spec 4.2 rig, in three.js coordinates (x, y up, z toward the camera)
LIGHTS = [('key', '#FFD9AE', 2.6, (-2.2, 3.0, 3.2)), ('fill', '#9EC6DC', 0.9, (2.6, 1.6, 2.0)), ('rim', '#D2E4FF', 1.6, (0.8, 2.6, -3.0))]
HEMI_SKY, HEMI_GROUND, HEMI_I = '#E9DFCB', '#2B333A', 0.55
VARIANTS = {
    'day': dict(lights=[('key', '#FFD9AE', 2.6, (-2.2, 3.0, 3.2)), ('fill', '#9EC6DC', 0.9, (2.6, 1.6, 2.0)), ('rim', '#D2E4FF', 2.6, (0.8, 2.6, -3.0))],
                sky='#E9DFCB', ground='#2B333A', hemi=0.55, backdrop='#46505C', suffix=''),
    'night': dict(lights=[('key', '#B9C9F2', 1.3, (-2.2, 3.0, 3.2)), ('fill', '#FFB26E', 0.95, (2.6, 1.2, 2.2)), ('rim', '#DCE8FF', 3.4, (0.8, 2.6, -3.0))],
                  sky='#323D5E', ground='#1A1612', hemi=0.45, backdrop='#171C28', suffix='-night'),
}
VARIANT = VARIANTS['day']
LIGHT_SCALE = 1.0          # Blender sun strength per three.js intensity (calibrated by eye against AgX)
BACKDROP = '#5A626B'
OPTIC_INTENSITY = 0.75


# ----------------------------------------------------------------------------------------------- optic stand-in
def _blur(a, s):
    k = np.exp(-0.5 * (np.arange(-3 * s, 3 * s + 1) / s) ** 2)
    k /= k.sum()
    a = np.apply_along_axis(lambda m: np.convolve(m, k, mode='same'), 0, a)
    return np.apply_along_axis(lambda m: np.convolve(m, k, mode='same'), 1, a)


def optic_mask(agent, optic, W=440, H=320):
    """Glyph coverage (0..1), glyph space metres: x in [-.22, .22], y in [-.16, .16], 1 px = 1 mm. Eye line y = +.03."""
    xs = (np.arange(W) + 0.5) / W * 0.44 - 0.22
    ys = (np.arange(H) + 0.5) / H * 0.32 - 0.16
    X, Y = np.meshgrid(xs, ys)
    px = 0.001
    cov = np.zeros((H, W))
    shape = optic['shape']
    for s in (-1, 1):
        if shape == 'pill':
            w, h, cx, cy = optic['w'], optic['h'], s * optic['x'], 0.03
            a = s * optic.get('slant', 0)
            x0, y0 = X - cx, Y - cy
            x = x0 * math.cos(a) + y0 * math.sin(a)
            y = -x0 * math.sin(a) + y0 * math.cos(a)
            if h >= w:
                d = np.hypot(x, np.maximum(np.abs(y) - (h - w), 0)) - w
            else:
                d = np.hypot(np.maximum(np.abs(x) - (w - h), 0), y) - h
            lid = optic.get('lidRest', 0)
            lid = lid[0 if s > 0 else 1] if isinstance(lid, (list, tuple)) else lid
            d = np.maximum(d, y - (h - lid * 2 * h))
        elif shape == 'round':
            r, cx, cy = optic['w'], s * optic['x'], 0.03
            rr = np.hypot(X - cx, Y - cy)
            d = np.maximum(rr - r, -(rr - r * optic.get('pupil', 0.35)))
        elif shape == 'orbit':
            r, cx, cy = optic['w'], s * optic['x'], 0.03
            rr = np.hypot(X - cx, Y - cy)
            ax, ay, tl = optic['extra']['orbit']
            x0, y0 = X - cx, Y - cy
            x = x0 * math.cos(tl * s) + y0 * math.sin(tl * s)
            y = -x0 * math.sin(tl * s) + y0 * math.cos(tl * s)
            er = np.sqrt((x / ax) ** 2 + (y / ay) ** 2)
            ring = np.abs(er - 1) * ay - optic.get('ring', 0.004) / 2
            d = np.minimum(rr - r, ring)
        elif shape == 'square':
            w, h, cx, cy = optic['w'], optic['h'], s * optic['x'], 0.03
            x, y = X - cx, Y - cy
            rc = 0.35 * min(w, h)
            d = np.hypot(np.maximum(np.abs(x) - (w - rc), 0), np.maximum(np.abs(y) - (h - rc), 0)) - rc
            d = np.maximum(d, y - (h - optic.get('lidRest', 0) * 2 * h))
        elif shape == 'ringFill':
            r, ring, cx, cy = optic['w'], optic['ring'], s * optic['x'], 0.03
            rr = np.hypot(X - cx, Y - cy)
            if s < 0:
                d = np.abs(rr - (r - ring / 2)) - ring / 2
            else:
                fill = optic.get('extra', {}).get('fill', [0.5, 1])[0]
                d = np.maximum(rr - r, (cy - r + 2 * r * fill) - 0 - Y) if False else np.maximum(rr - r, Y - (cy - r + 2 * r * fill))
                d = np.minimum(d, np.abs(rr - r) - 0.0025)
        elif shape == 'band':
            hw, hh = optic['w'], optic['h']
            d = np.maximum(np.abs(X) - hw, np.abs(Y - 0.03) - hh)
            cov = np.maximum(cov, np.clip(0.5 - d / px, 0, 1))
            dd = np.hypot(X, Y - 0.03) - optic['extra']['dot'][2]
            cov = np.maximum(cov, np.clip(0.5 - dd / px, 0, 1))
            break
        elif shape == 'triad':
            r = optic['w']
            for cxx in (-0.09, 0.0, 0.09):
                cov = np.maximum(cov, np.clip(0.5 - (np.hypot(X - cxx, Y - 0.03) - r) / px, 0, 1))
            break
        elif shape == 'slit':
            w, h, cx, cy = optic['w'], optic['h'], s * optic['x'], 0.03
            a = s * optic.get('slant', 0)
            x0, y0 = X - cx, Y - cy
            x = x0 * math.cos(a) + y0 * math.sin(a)
            y = -x0 * math.sin(a) + y0 * math.cos(a)
            d = (np.sqrt((x / w) ** 2 + (y / h) ** 2) - 1) * h
        elif shape == 'ring':
            r, ring, pup = optic['w'], optic['ring'], optic['pupil']
            cx, cy = s * optic['x'], 0.03
            x, y = X - cx, Y - cy
            rr = np.hypot(x, y)
            d = np.minimum(np.abs(rr - (r - ring / 2)) - ring / 2, rr - pup)
            brow = optic.get('extra', {}).get('browCut', 0.0)
            t = (cx - X) * s                       # positive toward the nose
            d = np.maximum(d, y - (0.60 * r - math.tan(brow + BROW_VISUAL) * t))
        elif shape == 'grid':
            gp, gap = optic['extra']['grid']['px'], optic['extra']['grid']['gap']
            pitch = gp + gap
            d = np.full_like(X, 1.0)
            cy0 = 0.012
            for rr_ in (-0.5, 0.5):
                for cc in (-1.5, -0.5, 0.5, 1.5):
                    x, y = X - cc * pitch, Y - (cy0 + rr_ * pitch)
                    q = np.maximum(np.abs(x), np.abs(y)) - gp / 2 + 0.004
                    dd = np.hypot(np.maximum(np.abs(x) - gp / 2 + 0.004, 0), np.maximum(np.abs(y) - gp / 2 + 0.004, 0)) - 0.004
                    d = np.minimum(d, dd)
            cov = np.maximum(cov, np.clip(0.5 - d / px, 0, 1))
            break
        else:
            raise ValueError(shape)
        cov = np.maximum(cov, np.clip(0.5 - d / px, 0, 1))
    if shape == 'pill' and optic.get('extra', {}).get('beamY'):
        bd = np.maximum(np.abs(X) - optic['extra']['beamHalf'], np.abs(Y - 0.03 - optic['extra']['beamY']) - optic['extra'].get('beamThickness', 0.003))
        cov = np.maximum(cov, np.clip(0.5 - bd / px, 0, 1))
    dot = optic.get('extra', {}).get('dot')
    if dot:
        d = np.hypot(X - dot[0], Y - dot[1]) - dot[2]
        cov = np.maximum(cov, np.clip(0.5 - d / px, 0, 1))
    return cov


BROW_VISUAL = 0.20      # added to the spec's 0.10 rad brow cut so the stern read survives at portrait size


def make_optic_image(agent, optic):
    cov = optic_mask(agent, optic)
    glow = _blur(cov, 4) * 0.45
    m = np.clip(cov + glow, 0, 1.5)
    hue = np.array(pal.lin(optic_hue(agent)))
    rgb = m[..., None] * hue[None, None, :]
    H, W = cov.shape
    img = bpy.data.images.new(f'optic_{agent}', W, H, alpha=False, float_buffer=True)
    img.colorspace_settings.name = 'Non-Color'
    rgba = np.concatenate([rgb, np.ones((H, W, 1))], -1).astype(np.float32)
    img.pixels.foreach_set(rgba.ravel())
    img.update()
    return img


def optic_hue(agent):
    return pal.load_look()['agents'][agent]['optic_hue']


def smoke_image(agent):
    """Render stand-in for the faceplate glass: deep smoked tone tinted toward the optic hue, soft inner falloff."""
    W, H = 440, 320
    xs = (np.arange(W) + 0.5) / W * 0.44 - 0.22
    ys = (np.arange(H) + 0.5) / H * 0.32 - 0.16
    X, Y = np.meshgrid(xs, ys)
    fall = np.exp(-((X / 0.20) ** 2 + (Y / 0.15) ** 2) * 1.3)
    base = np.array(pal.lin('#07141A'))
    hue = np.array(pal.lin(optic_hue(agent)))
    rgb = base[None, None, :] * (0.7 + 0.5 * fall[..., None]) + hue[None, None, :] * (0.085 * fall[..., None])
    img = bpy.data.images.new(f'smoke_{agent}', W, H, alpha=False, float_buffer=True)
    img.colorspace_settings.name = 'Non-Color'
    img.pixels.foreach_set(np.concatenate([rgb, np.ones((H, W, 1))], -1).astype(np.float32).ravel())
    img.update()
    return img


def render_materials(agent):
    """Render-only finish: ceramic roughness variation, cloth sheen, smoked low-gloss glass."""
    def inp(b, *names):
        for n in names:
            if n in b.inputs:
                return b.inputs[n]
    cm = bpy.data.materials['Ceramic • warm ivory']
    nt = cm.node_tree
    b = next(n for n in nt.nodes if n.type == 'BSDF_PRINCIPLED')
    noise = nt.nodes.new('ShaderNodeTexNoise')
    noise.inputs['Scale'].default_value, noise.inputs['Detail'].default_value = 9.0, 4.0
    mr = nt.nodes.new('ShaderNodeMapRange')
    mr.inputs['To Min'].default_value, mr.inputs['To Max'].default_value = 0.20, 0.40
    nt.links.new(noise.outputs['Fac'], mr.inputs['Value'])
    nt.links.new(mr.outputs['Result'], b.inputs['Roughness'])
    wm = bpy.data.materials.get('Wardrobe • palette')
    if wm:
        wb = next(n for n in wm.node_tree.nodes if n.type == 'BSDF_PRINCIPLED')
        for name, val in (('Sheen Weight', 0.45), ('Sheen Roughness', 0.45)):
            if name in wb.inputs:
                wb.inputs[name].default_value = val


def attach_optic(agent, optic, strength=3.0):
    mat = bpy.data.materials['Faceplate • optic glass']
    nt = mat.node_tree
    b = next(n for n in nt.nodes if n.type == 'BSDF_PRINCIPLED')
    sm = nt.nodes.new('ShaderNodeTexImage')
    sm.image = smoke_image(agent)
    sm.extension = 'EXTEND'
    nt.links.new(sm.outputs['Color'], b.inputs['Base Color'])
    b.inputs['Roughness'].default_value = 0.55
    for name, val in (('Coat Weight', 0.0), ('Specular IOR Level', 0.12)):
        if name in b.inputs:
            b.inputs[name].default_value = val
    t = nt.nodes.new('ShaderNodeTexImage')
    t.image = make_optic_image(agent, optic)
    t.extension = 'CLIP'
    nt.links.new(t.outputs['Color'], b.inputs['Emission Color'])
    b.inputs['Emission Strength'].default_value = strength * OPTIC_INTENSITY / 0.75


# ----------------------------------------------------------------------------------------------- scene setup
def hex_lin(h):
    return pal.lin(h)


def setup_world_and_lights(scene):
    w = bpy.data.worlds.new('rig')
    scene.world = w
    w.use_nodes = True
    nt = w.node_tree
    for n in list(nt.nodes):
        nt.nodes.remove(n)
    out = nt.nodes.new('ShaderNodeOutputWorld')
    tc = nt.nodes.new('ShaderNodeTexCoord')
    sep = nt.nodes.new('ShaderNodeSeparateXYZ')
    nt.links.new(tc.outputs['Generated'], sep.inputs['Vector'])
    mr = nt.nodes.new('ShaderNodeMapRange')
    mr.inputs['From Min'].default_value, mr.inputs['From Max'].default_value = -1.0, 1.0
    nt.links.new(sep.outputs['Z'], mr.inputs['Value'])
    mix = nt.nodes.new('ShaderNodeMix')
    mix.data_type = 'RGBA'
    nt.links.new(mr.outputs['Result'], mix.inputs['Factor'])
    mix.inputs['A'].default_value = (*hex_lin(VARIANT['ground']), 1)
    mix.inputs['B'].default_value = (*hex_lin(VARIANT['sky']), 1)
    hemi = nt.nodes.new('ShaderNodeBackground')
    hemi.inputs['Strength'].default_value = VARIANT['hemi'] * LIGHT_SCALE
    nt.links.new(mix.outputs['Result'], hemi.inputs['Color'])
    back = nt.nodes.new('ShaderNodeBackground')
    back.inputs['Color'].default_value = (*hex_lin(VARIANT['backdrop']), 1)
    back.inputs['Strength'].default_value = 1.0
    lp = nt.nodes.new('ShaderNodeLightPath')
    mixs = nt.nodes.new('ShaderNodeMixShader')
    nt.links.new(lp.outputs['Is Camera Ray'], mixs.inputs['Fac'])
    nt.links.new(hemi.outputs['Background'], mixs.inputs[1])
    nt.links.new(back.outputs['Background'], mixs.inputs[2])
    nt.links.new(mixs.outputs['Shader'], out.inputs['Surface'])
    target = Vector((0, 0, 1.25))
    for name, col, inten, (x, y, z) in VARIANT['lights']:
        ld = bpy.data.lights.new(name, 'SUN')
        ld.color = hex_lin(col)
        ld.energy = inten * LIGHT_SCALE
        ld.use_shadow = False
        o = bpy.data.objects.new(name, ld)
        scene.collection.objects.link(o)
        o.location = Vector((x, -z, y))
        d = (target - o.location).normalized()
        o.rotation_euler = d.to_track_quat('-Z', 'Y').to_euler()


def contact_ellipse(scene):
    bpy.ops.mesh.primitive_circle_add(vertices=48, radius=0.45, fill_type='NGON', location=(0, 0, 0.001))
    o = bpy.context.active_object
    m = bpy.data.materials.new('contact')
    m.use_nodes = True
    nt = m.node_tree
    for n in list(nt.nodes):
        nt.nodes.remove(n)
    out = nt.nodes.new('ShaderNodeOutputMaterial')
    tr = nt.nodes.new('ShaderNodeBsdfTransparent')
    em = nt.nodes.new('ShaderNodeEmission')
    em.inputs['Color'].default_value = (0, 0, 0, 1)
    tc = nt.nodes.new('ShaderNodeTexCoord')
    gr = nt.nodes.new('ShaderNodeTexGradient')
    gr.gradient_type = 'SPHERICAL'
    nt.links.new(tc.outputs['Generated'], gr.inputs['Vector'])
    ramp = nt.nodes.new('ShaderNodeValToRGB')
    ramp.color_ramp.elements[0].position, ramp.color_ramp.elements[1].position = 0.0, 1.0
    ramp.color_ramp.elements[0].color = (0.30, 0.30, 0.30, 1)
    ramp.color_ramp.elements[1].color = (0, 0, 0, 1)
    nt.links.new(gr.outputs['Fac'], ramp.inputs['Fac'])
    mx = nt.nodes.new('ShaderNodeMixShader')
    nt.links.new(ramp.outputs['Color'], mx.inputs['Fac'])
    nt.links.new(tr.outputs['BSDF'], mx.inputs[1])
    nt.links.new(em.outputs['Emission'], mx.inputs[2])
    nt.links.new(mx.outputs['Shader'], out.inputs['Surface'])
    m.surface_render_method = 'BLENDED'
    o.data.materials.append(m)
    o.visible_shadow = False
    return o


def pose_agent(S, agent, rest, yaw=0.0):
    """Parents the wardrobe pieces to the pivot empties (rigid, like the runtime skin binding), then poses the pivots."""
    robot = bpy.data.objects['robot']
    piv = {n: bpy.data.objects[n] for n in ('Head', 'Arm.L', 'Arm.R', 'Leg.L', 'Leg.R')}
    bpy.context.view_layer.update()
    for o in S['wardrobes'][agent]['objs']:
        pv = '.'.join(o.name.split('.')[1:-1])
        parent = robot if pv == 'root' else piv[BONE_PARENT.get(pv, pv)]
        mw = o.matrix_world.copy()
        o.parent = parent
        o.matrix_parent_inverse = parent.matrix_world.inverted() @ Matrix.Identity(4)
    if rest:
        for side, i in (('L', 0), ('R', 1)):
            s = -1 if side == 'L' else 1
            piv[f'Arm.{side}'].rotation_euler = Euler((rest['armX'][i], -s * rest['armZ'][i], 0), 'XYZ')
        piv['Head'].rotation_euler = Euler((rest['pitch'], -rest['roll'], yaw), 'ZYX') if False else Euler((rest['pitch'], -rest['roll'], yaw), 'XYZ')
    bpy.context.view_layer.update()


def set_proportions(agent):
    look = pal.load_look()
    px, py, pz = look['agents'][agent]['proportions']
    bpy.data.objects['robot'].scale = (px, pz, py)        # Blender (x, depth, up)


def tint_ceramic(agent):
    look = pal.load_look()
    m = bpy.data.materials['Ceramic • warm ivory']
    b = next(n for n in m.node_tree.nodes if n.type == 'BSDF_PRINCIPLED')
    b.inputs['Base Color'].default_value = (*hex_lin(look['agents'][agent]['ceramic']), 1)


def measured_extents():
    top, half = 0.0, 0.0
    for o in bpy.data.objects:
        if o.type != 'MESH' or o.name.startswith('Circle'):
            continue
        for c in o.bound_box:
            w = o.matrix_world @ Vector(c)
            top, half = max(top, w.z), max(half, abs(w.x))
    return top, half


def make_camera(scene, framing, agent, aspect, yaw_deg, look):
    top_sig, half = measured_extents()
    fov = rad(24)
    if framing == 'bust':
        top = min(max(top_sig + 0.04, 1.86), 2.24)
        bottom = min(1.10, top - 0.92)
        span = top - bottom
        centre = (top + bottom) / 2
        height = centre + 0.05
        yaw = 12.0
        aspect = 1.0
    else:                                                  # full and turn-*
        bottom, top = -0.02, top_sig + 0.08
        width = 2 * max(0.55, half + 0.08)
        span = max(top - bottom, width / aspect)
        centre = (top + bottom) / 2
        height = 1.10
        yaw = 18.0 if framing == 'full' else yaw_deg
    d = (span / 2) / math.tan(fov / 2) * 1.08
    cam = bpy.data.cameras.new('cam')
    cam.sensor_fit = 'VERTICAL'
    cam.angle_y = fov
    cam.clip_start, cam.clip_end = 0.05, 60
    o = bpy.data.objects.new('cam', cam)
    scene.collection.objects.link(o)
    a = rad(yaw)
    o.location = Vector((d * math.sin(a), -d * math.cos(a), height))
    tgt = Vector((0, 0, centre))
    o.rotation_euler = (tgt - o.location).normalized().to_track_quat('-Z', 'Y').to_euler()
    scene.camera = o
    return o


def render_to(scene, path, w, h):
    scene.render.resolution_x, scene.render.resolution_y = w, h
    scene.render.filepath = str(path)
    bpy.ops.render.render(write_still=True)


def configure_eevee(scene, samples):
    scene.render.engine = 'BLENDER_EEVEE'
    scene.eevee.taa_render_samples = samples
    scene.render.film_transparent = False
    scene.view_settings.view_transform = 'AgX'
    scene.view_settings.look = 'None'
    scene.view_settings.exposure = 0.0
    scene.render.image_settings.file_format = 'PNG'
    scene.render.image_settings.color_mode = 'RGB'
    scene.render.resolution_percentage = 100


# ----------------------------------------------------------------------------------------------- image io
def read_png(path):
    img = bpy.data.images.load(str(path))
    w, h = img.size
    a = np.array(img.pixels[:], dtype=np.float32).reshape(h, w, 4)[::-1, :, :3]     # top-first
    bpy.data.images.remove(img)
    return a


def write_png(path, arr_top_first):
    a = np.clip(arr_top_first, 0, 1)[::-1]
    h, w = a.shape[:2]
    img = bpy.data.images.new('out', w, h, alpha=False)
    img.colorspace_settings.name = 'Non-Color'
    rgba = np.concatenate([a[..., :3], np.ones((h, w, 1), np.float32)], -1).astype(np.float32)
    img.pixels.foreach_set(rgba.ravel())
    img.filepath_raw = str(path)
    img.file_format = 'PNG'
    img.save()
    bpy.data.images.remove(img)


def fit(a, w, h):
    """Area-average resize of an (H, W, C) top-first array to (h, w)."""
    H, W = a.shape[:2]
    ys = np.linspace(0, H, h + 1).astype(int)
    xs = np.linspace(0, W, w + 1).astype(int)
    out = np.zeros((h, w, a.shape[2]), np.float32)
    for i in range(h):
        for j in range(w):
            out[i, j] = a[ys[i]:max(ys[i + 1], ys[i] + 1), xs[j]:max(xs[j + 1], xs[j] + 1)].mean((0, 1))
    return out


def downscale(a, f):
    H, W = a.shape[:2]
    H2, W2 = H // f, W // f
    return a[:H2 * f, :W2 * f].reshape(H2, f, W2, f, -1).mean((1, 3))


# ----------------------------------------------------------------------------------------------- stills
def render_stills(agents, views, out, samples, px, variant='day', tag='-v2'):
    global VARIANT
    VARIANT = VARIANTS[variant]
    t0 = time.time()
    look = pal.load_look()
    for a in agents:
        S = build.build_scene([a])
        scene = bpy.context.scene
        configure_eevee(scene, samples)
        setup_world_and_lights(scene)
        tint_ceramic(a)
        attach_optic(a, look['optic'][a])
        render_materials(a)
        pose_agent(S, a, REST[a], yaw=0.12)
        set_proportions(a)          # after the wardrobe is parented to the pivots, so garments scale with the body
        ce = contact_ellipse(scene)
        done = {}
        for v in views:
            if v.startswith('turn'):
                yaw = float(v[4:])
                rest = None
            else:
                rest = REST[a]
            # neutral pose for turnarounds, rest pose for the portraits
            if v.startswith('turn'):
                for n in ('Head', 'Arm.L', 'Arm.R', 'Leg.L', 'Leg.R'):
                    bpy.data.objects[n].rotation_euler = (0, 0, 0)
            else:
                pose_agent_apply(a)
            aspect = 1.0 if v == 'bust' else 0.8
            framing = 'bust' if v == 'bust' else ('full' if v == 'full' else 'turn')
            cam = make_camera(scene, framing, a, aspect, yaw if v.startswith('turn') else 0, look)
            ce.hide_render = (v == 'bust')
            w, h = (px, px) if v == 'bust' else (int(round(px * 0.8)), px)
            path = out / f'{a}-{v}{tag}{VARIANT["suffix"]}.png'
            render_to(scene, path, w, h)
            done[v] = path
            bpy.data.objects.remove(cam)
            print(f'[render] {path.name} ({time.time() - t0:.0f}s)')
        make_sheet(a, done, out, f'{a}-sheet{tag}{VARIANT["suffix"]}.png')


def pose_agent_apply(a):
    rest = REST[a]
    for side, i in (('L', 0), ('R', 1)):
        s = -1 if side == 'L' else 1
        bpy.data.objects[f'Arm.{side}'].rotation_euler = Euler((rest['armX'][i], -s * rest['armZ'][i], 0), 'XYZ')
    bpy.data.objects['Head'].rotation_euler = Euler((rest['pitch'], -rest['roll'], 0.12), 'XYZ')
    bpy.context.view_layer.update()


def make_sheet(a, done, out, name):
    tiles = []
    order = [v for v in ('turn0', 'turn35', 'turn90', 'turn180') if v in done]
    row1 = [fit(read_png(done[v]), 410, 512) for v in order]
    row2 = []
    if 'bust' in done:
        row2.append(fit(read_png(done['bust']), 512, 512))
    if 'full' in done:
        row2.append(fit(read_png(done['full']), 410, 512))
    rows = []
    for r in (row1, row2):
        if r:
            rows.append(np.concatenate(r, 1))
    W = max(x.shape[1] for x in rows)
    rows = [np.pad(x, ((0, 0), (0, W - x.shape[1]), (0, 0))) for x in rows]
    write_png(out / name, np.concatenate(rows, 0))


# ----------------------------------------------------------------------------------------------- silhouettes
def render_silhouette_set(agents, out, size=(384, 640)):
    """Returns {agent_or_chassis: {view: top-first float array (H, W) in 0..1, 1 = inside}}."""
    res = {}
    W, H = size
    for a in ['chassis'] + agents:
        S = build.build_scene([] if a == 'chassis' else [a])
        scene = bpy.context.scene
        scene.render.engine = 'BLENDER_WORKBENCH'
        sh = scene.display.shading
        sh.light, sh.color_type, sh.single_color = 'FLAT', 'SINGLE', (0, 0, 0)
        sh.show_object_outline = False
        sh.show_specular_highlight = False
        scene.display.render_aa = '8'
        w = bpy.data.worlds.new('w')
        w.color = (1, 1, 1)
        scene.world = w
        scene.view_settings.view_transform = 'Standard'
        scene.render.film_transparent = False
        scene.render.image_settings.file_format = 'PNG'
        if a != 'chassis':
            set_proportions(a)
            wr = bpy.data.objects.get(f'wardrobe.{a}')
            if wr:
                wr.scale = bpy.data.objects['robot'].scale
        res[a] = {}
        for view, yaw in (('front', 0.0), ('tq', 35.0), ('side', 90.0)):
            cam = bpy.data.cameras.new('c')
            cam.sensor_fit = 'VERTICAL'
            cam.angle_y = rad(6.0)
            d = (2.6 / 2) / math.tan(rad(3.0))
            o = bpy.data.objects.new('c', cam)
            scene.collection.objects.link(o)
            ya = rad(yaw)
            centre = 1.15
            o.location = Vector((d * math.sin(ya), -d * math.cos(ya), centre))
            o.rotation_euler = (Vector((0, 0, centre)) - o.location).normalized().to_track_quat('-Z', 'Y').to_euler()
            scene.camera = o
            cam.clip_end = 200
            p = out / f'_sil_{a}_{view}.png'
            render_to(scene, p, W, H)
            arr = read_png(p)
            res[a][view] = 1.0 - arr.mean(2)
            p.unlink()
            bpy.data.objects.remove(o)
    return res


def iou(a, b):
    a, b = a > 0.5, b > 0.5
    u = (a | b).sum()
    return float((a & b).sum() / u) if u else 1.0


def run_silhouettes(agents, out):
    raw = render_silhouette_set(agents, out)
    names = ['chassis'] + agents
    report = {'note': 'IoU of flat silhouettes, feet aligned, one common scale (same camera), proportions applied. '
                      'chassis = bare Kouros body (baseline); lower is more distinct.', 'sizes': {}}
    sheets = {}
    for px_h in (24, 64, 256):
        f = 640 // px_h if 640 % px_h == 0 else None
        for view in ('front', 'tq', 'side'):
            ims = {}
            for n in names:
                a = raw[n][view]
                if px_h == 256:
                    small = fit(a[..., None], 154, 256)[..., 0]
                else:
                    small = fit(a[..., None], max(1, int(round(384 * px_h / 640))), px_h)[..., 0]
                ims[n] = small
            M = {}
            for n1 in names:
                for n2 in names:
                    if n1 < n2:
                        M[f'{n1}|{n2}'] = round(iou(ims[n1], ims[n2]), 3)
            res = {n: np.clip(ims[n] - ims['chassis'], 0, 1) for n in names if n != 'chassis'}
            R = {f'{n1}|{n2}': round(iou(res[n1], res[n2]), 3) for n1 in res for n2 in res if n1 < n2}
            delta = {n: round(float(np.abs((ims[n] > 0.5) ^ (ims['chassis'] > 0.5)).sum() / max((ims['chassis'] > 0.5).sum(), 1)), 3) for n in res}
            vals = [v for k, v in M.items() if not k.startswith('chassis|') and '|chassis' not in k]
            report['sizes'].setdefault(str(px_h), {})[view] = {
                'pairwise': M,
                'maxAgentPair': max(vals) if vals else None,
                'meanAgentPair': round(sum(vals) / len(vals), 3) if vals else None,
                'vsChassis': {n: M.get(f'chassis|{n}', M.get(f'{n}|chassis')) for n in agents},
                'residualIoU': R,
                'maxResidualPair': max(R.values()) if R else None,
                'addedAreaVsChassis': delta,
            }
            if px_h in (24, 64):
                up = 6 if px_h == 24 else 4
                tiles = [np.kron(1 - ims[n], np.ones((up, up)))[..., None].repeat(3, 2) for n in names]
                Hh = max(t.shape[0] for t in tiles)
                tiles = [np.pad(t, ((Hh - t.shape[0], 0), (3, 3), (0, 0)), constant_values=1.0) for t in tiles]
                sheets[(px_h, view)] = np.concatenate(tiles, 1)
    for (px_h, view), arr in sheets.items():
        write_png(out / f'silhouettes-v3-{view}-{px_h}px.png', arr)
    # one big comparison sheet at 256 px, front and three-quarter, in agent order (the chassis baseline first)
    big = []
    for view in ('front', 'tq', 'side'):
        big.append(np.concatenate([1 - fit(raw[n][view][..., None], 154, 256)[..., 0:1].repeat(3, 2) for n in names], 1))
    write_png(out / 'silhouettes-v3-256px.png', np.concatenate(big, 0))
    report['order'] = names
    (out / 'silhouettes-v3.json').write_text(json.dumps(report, indent=1))
    print(json.dumps({s: {v: {'max': d['maxAgentPair'], 'mean': d['meanAgentPair']} for v, d in vv.items()} for s, vv in report['sizes'].items()}))


FONT = {
    'A': '01110,10001,10001,11111,10001,10001,10001', 'B': '11110,10001,10001,11110,10001,10001,11110', 'C': '01110,10001,10000,10000,10000,10001,01110',
    'D': '11110,10001,10001,10001,10001,10001,11110', 'E': '11111,10000,10000,11110,10000,10000,11111', 'F': '11111,10000,10000,11110,10000,10000,10000',
    'G': '01110,10001,10000,10111,10001,10001,01111', 'H': '10001,10001,10001,11111,10001,10001,10001', 'I': '01110,00100,00100,00100,00100,00100,01110',
    'K': '10001,10010,10100,11000,10100,10010,10001', 'L': '10000,10000,10000,10000,10000,10000,11111', 'M': '10001,11011,10101,10101,10001,10001,10001',
    'N': '10001,11001,10101,10011,10001,10001,10001', 'O': '01110,10001,10001,10001,10001,10001,01110', 'P': '11110,10001,10001,11110,10000,10000,10000',
    'R': '11110,10001,10001,11110,10100,10010,10001', 'S': '01111,10000,10000,01110,00001,00001,11110', 'T': '11111,00100,00100,00100,00100,00100,00100',
    'U': '10001,10001,10001,10001,10001,10001,01110', 'W': '10001,10001,10001,10101,10101,11011,10001', 'X': '10001,10001,01010,00100,01010,10001,10001',
    'Y': '10001,10001,01010,00100,00100,00100,00100', '-': '00000,00000,00000,11111,00000,00000,00000', ' ': '00000,00000,00000,00000,00000,00000,00000',
}


def draw_text(img, text, x, y, scale=2, color=(0.92, 0.92, 0.92)):
    for ch in text.upper():
        rows = FONT.get(ch, FONT[' ']).split(',')
        for ry, row in enumerate(rows):
            for rx, bit in enumerate(row):
                if bit == '1':
                    img[y + ry * scale: y + (ry + 1) * scale, x + rx * scale: x + (rx + 1) * scale] = color
        x += 6 * scale


def make_lineup(agents, out, tag='-v3', name=None):
    n = len(agents)
    tw, th = (400, 500) if n <= 4 else (300, 375)
    for var in ('day', 'night'):
        rows = []
        for view in ('turn0', 'turn35'):
            tiles = [fit(read_png(out / f'{a}-{view}{tag}{VARIANTS[var]["suffix"]}.png'), tw, th) for a in agents]
            rows.append(np.concatenate(tiles, 1))
        write_png(out / (name or f'lineup{tag}') .replace('.png', '') .__add__(VARIANTS[var]['suffix'] + '.png'), np.concatenate(rows, 0))


def palette_sheet(out, fname='palette-v3.png'):
    look = pal.load_look()
    roster = pal.ROSTER
    cell, gap, top = 118, 8, 34
    fields = [lambda r: r['ceramic'], lambda r: r['cloth'][0], lambda r: r['cloth'][1], lambda r: r.get('accent') or r['trim'],
              lambda r: r['trim'], lambda r: r['metal']['color'], lambda r: r['optic_hue']]
    W = len(roster) * (cell + gap) + gap
    H = top + len(fields) * (cell // 2 + gap) + gap + 40
    img = np.full((H, W, 3), 0.11, np.float32)
    for c, a in enumerate(roster):
        r = look['agents'][a]
        x0 = gap + c * (cell + gap)
        draw_text(img, 'GROWTH' if a == 'growth_measurement' else a, x0, 10, 2)
        for k, f in enumerate(fields):
            y0 = top + k * (cell // 2 + gap)
            img[y0:y0 + cell // 2, x0:x0 + cell] = np.array(pal.hex_rgb(f(r)), np.float32)
        y0 = top + len(fields) * (cell // 2 + gap)
        dom = look['agents'][a]
        hx = dom.get('accent') if a in ('watcher', 'strix', 'polybot') else (dom['cloth'][1] if a == 'henry' else dom['cloth'][0])
        img[y0:y0 + 22, x0:x0 + cell] = np.array(pal.hex_rgb(hx), np.float32)
    # row legend on the right edge is omitted: rows are ceramic, cloth 1, cloth 2, accent, trim, metal, optic hue, dominant strip
    write_png(out / fname, img)


def main(argv):
    opts = {'agents': build.DEFAULT_AGENTS, 'views': ['turn0', 'turn35', 'turn90', 'turn180', 'bust', 'full'], 'out': KIT_DIR / 'review',
            'samples': 24, 'px': 1024, 'sil': False, 'stills': True, 'variants': ['day'], 'color': 'base', 'lineup': False, 'palette': False, 'tag': '-v2', 'lineup_name': None}
    it = iter(argv)
    for a in it:
        if a == '--agents':
            opts['agents'] = next(it).split(',')
        elif a == '--views':
            opts['views'] = next(it).split(',')
        elif a == '--out':
            opts['out'] = Path(next(it))
        elif a == '--samples':
            opts['samples'] = int(next(it))
        elif a == '--px':
            opts['px'] = int(next(it))
        elif a == '--sil':
            opts['sil'] = True
        elif a == '--tag':
            opts['tag'] = next(it)
        elif a == '--all':
            opts['agents'] = pal.ROSTER
        elif a == '--lineup-name':
            opts['lineup_name'] = next(it)
        elif a == '--color':
            opts['color'] = next(it)
        elif a == '--variants':
            opts['variants'] = next(it).split(',')
        elif a == '--lineup':
            opts['lineup'] = True
        elif a == '--palette-sheet':
            opts['palette'] = True
        elif a == '--no-stills':
            opts['stills'] = False
    out = Path(opts['out'])
    out.mkdir(parents=True, exist_ok=True)
    pal.COLOR = opts['color']
    if opts['stills']:
        for var in opts['variants']:
            render_stills(opts['agents'], opts['views'], out, opts['samples'], opts['px'], var, opts['tag'])
    if opts['lineup']:
        make_lineup(opts['agents'], out, opts['tag'], opts['lineup_name'])
    if opts['palette']:
        palette_sheet(out, 'palette' + opts['tag'] + '.png')
    if opts['sil']:
        run_silhouettes(opts['agents'], out)


if __name__ == '__main__':
    main(sys.argv[sys.argv.index('--') + 1:] if '--' in sys.argv else [])
