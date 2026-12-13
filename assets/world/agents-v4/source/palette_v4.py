"""Palette for the agents kit v4: the single source of colour for Blender.

Blender never types a hex that is not in this file, and this file never disagrees with the C1 identity
export. `load_look()` reads `agent-look.json` (written by `scripts/export-agent-look.mjs` from
`world/shared/agentLook.ts`) when it exists and CHECKS it against the Appendix B table below; any
difference raises `AgentLookMismatch`. When the JSON does not exist yet the fallback table is used and the
manifest records `lookSource: "fallback"`.

Outputs (Blender images, saved as PNG next to the kit):
  * wardrobe palette  : `palette_base.png` + `palette_orm.png`, 128x128, nearest, 8 columns x 16 rows,
                        cell 16 x 8 px. Column = slot, row = agent (ROSTER order), row 12 = shared neutrals.
  * chassis trim      : `chassis_trim_base.png` + `chassis_trim_orm.png`, 64x64, 4 x 4 cells of 16 px.
glTF convention: v = (row * 8 + 4) / 128 with the origin at the PNG's top-left. Blender stores images
bottom-up and the exporter flips V, so `uv_for()` returns the Blender-space V (1 - v_gltf).
"""
import json
import os
import sys
from pathlib import Path

try:
    import numpy as np
except ImportError:      # the look check is usable without numpy; images are built inside Blender
    np = None

HERE = Path(__file__).resolve().parent
KIT_DIR = HERE.parent                              # assets/world/agents-v4
REPO = HERE.parents[3]                             # worktree / repo root

ROSTER = ['henry', 'librarian', 'reader', 'watcher', 'steward', 'strix', 'financier',
          'forecaster', 'council', 'polybot', 'picker', 'growth_measurement']

# Slots (columns) of the wardrobe palette.
SLOT_CERAMIC, SLOT_CLOTH1, SLOT_CLOTH2, SLOT_ENAMEL, SLOT_METAL, SLOT_DARK, SLOT_VELLUM, SLOT_ACCENT = range(8)
# Shared neutrals live on row 12; the cell index is the column.
NEUTRAL_ROW = 12
NEUTRALS = ['leather', 'vellum', 'graphite', 'glass']

# Appendix B (hex are the ones in the approved spec). cloth, metal(color, rough, metal), ceramic, trim, optic hue.
FALLBACK = {
    #                 trim       cloth1     cloth2     metal      m.r   m.m   ceramic    optic
    'henry':       ('#F0E6D0', '#ECE4D3', '#13262C', '#E2CF9E', 0.25, 0.90, '#F1E9D8', '#F6E9C9', (1, 1, 1)),
    'librarian':   ('#8B7E6F', '#3B3027', '#5A4A3B', '#8A7350', 0.32, 0.85, '#E9E0CC', '#D8C8F4', (1, 1.07, 1)),
    'reader':      ('#4FD1C5', '#1E4848', '#2E6462', '#B58A4A', 0.32, 0.85, '#EEE7D6', '#A6F0D6', (0.94, 1.02, 0.96)),
    'watcher':     ('#9FB8D8', '#2E435C', '#263849', '#555B6E', 0.32, 0.85, '#E4E6E2', '#C6DBFA', (1, 1, 1)),
    'steward':     ('#7FA890', '#5A3D29', '#6D6450', '#8C7A52', 0.32, 0.85, '#E8DCC4', '#B6ECCB', (1.06, 1, 1.02)),
    'strix':       ('#8C4A5C', '#2A3036', '#3A424A', '#4A4E54', 0.32, 0.85, '#A6B0AC', '#F2C4D6', (1.10, 1.04, 1.05)),
    'financier':   ('#C4A35A', '#4A2230', '#2C1A20', '#B8964E', 0.30, 0.90, '#ECE3CF', '#E9EDF5', (1, 1, 1)),
    'forecaster':  ('#8E7CC3', '#34365F', '#4B4E86', '#A08555', 0.32, 0.85, '#D3DFE0', '#CEC4F6', (1, 1, 1)),
    'council':     ('#A87BA8', '#6E6863', '#57524E', '#A08555', 0.32, 0.85, '#E7E2D8', '#EEC8EC', (1, 1, 1)),
    'polybot':     ('#5F7FA8', '#39424C', '#2A2F36', '#555B6E', 0.32, 0.85, '#DADDDC', '#B6C4F4', (1, 1, 1)),
    'picker':      ('#8FA85F', '#6A7150', '#8A7A55', '#A08555', 0.32, 0.85, '#E2D4B5', '#D6EDB2', (1, 0.95, 1)),
    'growth_measurement': ('#6BB464', '#2F4A34', '#556048', '#A08555', 0.32, 0.85, '#E6E3CF', '#BDEFB8', (1, 1, 1)),
}
FALLBACK_NEUTRALS = {'leather': '#3E3027', 'vellum': '#DCCDAE', 'graphite': '#2A2F33', 'glass': '#07141A'}
# Signature numbers from Appendix B (world metres, after proportions) for the four checkpoint agents.
FALLBACK_SILHOUETTE = {'henry': (1.80, 0.48), 'librarian': (2.19, 0.30), 'strix': (2.00, 0.45), 'polybot': (1.80, 0.35)}
FALLBACK_OPTIC = {
    'henry': dict(shape='pill', w=0.034, h=0.060, x=0.085, slant=0.0, lidRest=0.18),
    'librarian': dict(shape='slit', w=0.060, h=0.022, x=0.080, slant=-0.05, lidRest=0.0),
    'strix': dict(shape='ring', w=0.050, h=0.050, x=0.095, slant=0.0, lidRest=0.0),
    'polybot': dict(shape='grid', w=0.086, h=0.040, x=0.0, slant=0.0, lidRest=0.0),
}


# Proposals layered on top of the checked look (second pass, 2026-12-01). They are NOT in agent-look.json: the check above
# stays strict, and the manifest records every proposal so C1 can adopt or reject it.
V2_PROPOSALS = {}
COLOR = os.environ.get('PALETTE_COLOR', 'base')       # 'base' = agent-look.json as approved; 'v2' = agent-look-color-v2.json overlay
OVERLAY_FILES = {'v2': KIT_DIR / 'agent-look-color-v2.json', 'v3': KIT_DIR / 'agent-look-color-v3.json'}


class AgentLookMismatch(RuntimeError):
    pass


def hex_rgb(h):
    h = h.lstrip('#')
    return tuple(int(h[i:i + 2], 16) / 255.0 for i in (0, 2, 4))


def srgb_to_linear(c):
    return tuple((v / 12.92) if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in c)


def lin(h):
    return srgb_to_linear(hex_rgb(h))


def look_candidates():
    env = os.environ.get('AGENT_LOOK_JSON')
    out = [Path(env)] if env else []
    out += [
        KIT_DIR / 'agent-look.json',
        KIT_DIR / 'source' / 'agentLook.json',
        REPO.parent / 'world-c1-agent-look-20261201' / 'assets' / 'world' / 'agents-v4' / 'agent-look.json',
    ]
    return out


def _fallback_row(a):
    t = FALLBACK[a]
    return {
        'trim': t[0], 'cloth': [t[1], t[2]],
        'metal': {'color': t[3], 'roughness': t[4], 'metalness': t[5]},
        'ceramic': t[6], 'optic_hue': t[7], 'proportions': list(t[8]),
    }


def _close(a, b, eps=1e-9):
    return abs(float(a) - float(b)) <= eps


def check_against_fallback(data):
    """Raises AgentLookMismatch listing every field where the JSON differs from the Appendix B table."""
    diffs = []
    agents = data.get('agents', {})
    for a in ROSTER:
        if a not in agents:
            diffs.append(f'{a}: missing from JSON')
            continue
        j, f = agents[a], _fallback_row(a)
        if j.get('trim', '').upper() != f['trim'].upper():
            diffs.append(f"{a}.trim {j.get('trim')} != {f['trim']}")
        for i in (0, 1):
            if j['cloth'][i].upper() != f['cloth'][i].upper():
                diffs.append(f"{a}.cloth[{i}] {j['cloth'][i]} != {f['cloth'][i]}")
        if j['metal']['color'].upper() != f['metal']['color'].upper():
            diffs.append(f"{a}.metal.color {j['metal']['color']} != {f['metal']['color']}")
        for k in ('roughness', 'metalness'):
            if not _close(j['metal'][k], f['metal'][k]):
                diffs.append(f"{a}.metal.{k} {j['metal'][k]} != {f['metal'][k]}")
        if j['ceramic'].upper() != f['ceramic'].upper():
            diffs.append(f"{a}.ceramic {j['ceramic']} != {f['ceramic']}")
        if j['optic']['hue'].upper() != f['optic_hue'].upper():
            diffs.append(f"{a}.optic.hue {j['optic']['hue']} != {f['optic_hue']}")
        if any(not _close(x, y) for x, y in zip(j['proportions'], f['proportions'])):
            diffs.append(f"{a}.proportions {j['proportions']} != {f['proportions']}")
        if j.get('paletteRow') != ROSTER.index(a):
            diffs.append(f"{a}.paletteRow {j.get('paletteRow')} != {ROSTER.index(a)}")
        if a in FALLBACK_SILHOUETTE:
            ty, hw = FALLBACK_SILHOUETTE[a]
            s = j['silhouette']
            if not (_close(s['signatureTopY'], ty) and _close(s['halfWidth'], hw)):
                diffs.append(f"{a}.silhouette {s} != {ty}/{hw}")
        if a in FALLBACK_OPTIC:
            for k, v in FALLBACK_OPTIC[a].items():
                jv = j['optic'].get(k)
                if (isinstance(v, str) and jv != v) or (not isinstance(v, str) and not _close(jv, v)):
                    diffs.append(f"{a}.optic.{k} {jv} != {v}")
    n = data.get('neutrals', {})
    for k, v in FALLBACK_NEUTRALS.items():
        key = {'glass': 'faceplateGlass', 'graphite': 'graphiteJoints'}.get(k, k)
        if n.get(key, '').upper() != v.upper():
            diffs.append(f'neutrals.{key} {n.get(key)} != {v}')
    if diffs:
        raise AgentLookMismatch('agent-look.json disagrees with the Appendix B fallback:\n  ' + '\n  '.join(diffs))


def load_look():
    """Returns dict(source, path, version, agents{id: row}, neutrals, silhouette, optic)."""
    path = next((p for p in look_candidates() if p.exists()), None)
    agents, neutrals, silhouette, optic = {}, dict(FALLBACK_NEUTRALS), dict(FALLBACK_SILHOUETTE), {}
    version, source = 'v2.0-2026-12-01 (Appendix B fallback)', 'fallback'
    data = None
    if path is not None:
        data = json.loads(path.read_text())
        check_against_fallback(data)
        source, version = 'agent-look.json', data.get('version', '?')
    for a in ROSTER:
        row = _fallback_row(a)
        if data is not None:
            j = data['agents'][a]
            row['vellum'] = j.get('vellum')
            row['leather'] = j.get('leather')
            row['accent'] = j.get('accent')
            if a in FALLBACK_SILHOUETTE:
                silhouette[a] = (j['silhouette']['signatureTopY'], j['silhouette']['halfWidth'])
            optic[a] = j['optic']
        agents[a] = row
    if data is not None:
        n = data['neutrals']
        neutrals = {'leather': n['leather'], 'vellum': n['vellum'], 'graphite': n['graphiteJoints'], 'glass': n['faceplateGlass']}
    if COLOR in OVERLAY_FILES:
        ov = json.loads(OVERLAY_FILES[COLOR].read_text())
        for a, f in ov['agents'].items():
            for k in ('cloth', 'ceramic', 'accent', 'vellum'):
                if k in f:
                    agents[a][k] = f[k]
            if 'metal' in f:
                agents[a]['metal'] = f['metal']
        source += '+color-' + COLOR
    for a in FALLBACK_OPTIC:
        optic.setdefault(a, dict(FALLBACK_OPTIC[a]))
    return dict(source=source, path=str(path) if path else None, version=version, agents=agents,
                neutrals=neutrals, silhouette=silhouette, optic=optic, color=COLOR)


# ---------------------------------------------------------------------------------------------- images
GRID_W, GRID_H, CELL_W, CELL_H = 8, 16, 16, 8       # 128 x 128


def uv_for(agent, slot):
    """Blender-space UV (cell centre) of a wardrobe palette cell. glTF v = (row*8+4)/128 from the top."""
    row = ROSTER.index(agent)
    return ((slot * CELL_W + CELL_W / 2) / 128.0, 1.0 - (row * CELL_H + CELL_H / 2) / 128.0)


def neutral_uv(name):
    col = NEUTRALS.index(name)
    return ((col * CELL_W + CELL_W / 2) / 128.0, 1.0 - (NEUTRAL_ROW * CELL_H + CELL_H / 2) / 128.0)


def uv_to_gltf_cell(u, v_blender):
    """Inverse of the above, for the validator: returns (col, row) of the cell under a Blender UV."""
    return int(u * 128 // CELL_W), int((1.0 - v_blender) * 128 // CELL_H)


def wardrobe_cells(look):
    """Returns {(row, col): (linear_rgb, roughness, metalness)} for the wardrobe palette."""
    cells = {}
    for a in ROSTER:
        r = look['agents'][a]
        row = ROSTER.index(a)
        n = look['neutrals']
        metal = (lin(r['metal']['color']), r['metal']['roughness'], r['metal']['metalness'])
        enamel = metal if a == 'henry' else (lin(r['trim']), 0.45, 0.10)       # Henry's enamel is white-gold
        vellum = lin(r.get('vellum') or n['vellum'])
        leather = lin(r.get('leather') or n['leather'])
        accent = lin(r['accent']) if r.get('accent') else lin(r['trim'])
        cells[(row, SLOT_CERAMIC)] = (lin(r['ceramic']), 0.28, 0.0)
        cells[(row, SLOT_CLOTH1)] = (lin(r['cloth'][0]), 0.92, 0.0)
        cells[(row, SLOT_CLOTH2)] = (lin(r['cloth'][1]), 0.92, 0.0)
        cells[(row, SLOT_ENAMEL)] = enamel
        cells[(row, SLOT_METAL)] = metal
        cells[(row, SLOT_DARK)] = (leather, 0.70, 0.0)
        cells[(row, SLOT_VELLUM)] = (vellum, 0.85, 0.0)
        cells[(row, SLOT_ACCENT)] = (accent, 0.45, 0.10)
    n = look['neutrals']
    cells[(NEUTRAL_ROW, 0)] = (lin(n['leather']), 0.70, 0.0)
    cells[(NEUTRAL_ROW, 1)] = (lin(n['vellum']), 0.85, 0.0)
    cells[(NEUTRAL_ROW, 2)] = (lin(n['graphite']), 0.65, 0.2)
    cells[(NEUTRAL_ROW, 3)] = (lin(n['glass']), 0.24, 0.0)
    return cells


def build_wardrobe_arrays(look):
    """Base and ORM arrays, row 0 at the TOP (PNG order). ORM: R = 1 (no AO), G = roughness, B = metalness."""
    base = np.zeros((128, 128, 3), np.float32)
    orm = np.zeros((128, 128, 3), np.float32)
    orm[..., 0] = 1.0
    base[...] = (0.5, 0.5, 0.5)
    for (row, col), (rgb, rough, metal) in wardrobe_cells(look).items():
        y0, x0 = row * CELL_H, col * CELL_W
        base[y0:y0 + CELL_H, x0:x0 + CELL_W] = rgb
        orm[y0:y0 + CELL_H, x0:x0 + CELL_W] = (1.0, rough, metal)
    return base, orm


# Chassis trim palette (graphite and brass, as detail-v4 does): 4 x 4 cells of 16 px = 64 x 64.
TRIM_CELLS = {
    'graphite': ((0.026, 0.038, 0.041), 0.62, 0.0),     # joint rubber
    'brass': ((0.56, 0.36, 0.15), 0.34, 1.0),           # brushed hardware
    'bronze': ((0.30, 0.18, 0.09), 0.42, 1.0),          # fasteners
    'steel': ((0.10, 0.11, 0.115), 0.38, 1.0),          # bearing steel
    'glass': ((0.012, 0.035, 0.042), 0.12, 0.0),        # chest reader glass
    'tread': ((0.018, 0.022, 0.024), 0.85, 0.0),        # sole rubber
}
TRIM_NAMES = list(TRIM_CELLS)


def trim_uv(cell):
    i = TRIM_NAMES.index(cell)
    gx, gy = i % 4, i // 4
    return ((gx + 0.5) / 4.0, 1.0 - (gy + 0.5) / 4.0)


def build_trim_arrays():
    base = np.zeros((64, 64, 3), np.float32)
    orm = np.zeros((64, 64, 3), np.float32)
    orm[..., 0] = 1.0
    for i, key in enumerate(TRIM_NAMES):
        col, rough, metal = TRIM_CELLS[key]
        gx, gy = i % 4, i // 4
        base[gy * 16:(gy + 1) * 16, gx * 16:(gx + 1) * 16] = col
        orm[gy * 16:(gy + 1) * 16, gx * 16:(gx + 1) * 16] = (1.0, rough, metal)
    return base, orm


def save_png(path, arr_top_first, linear_to_srgb):
    """Writes an RGB PNG with numpy only (no PIL in Blender's python): used for the shipped palette files."""
    import struct
    import zlib
    a = np.clip(arr_top_first, 0, 1)
    if linear_to_srgb:
        a = np.where(a <= 0.0031308, a * 12.92, 1.055 * np.power(np.maximum(a, 1e-9), 1 / 2.4) - 0.055)
    a8 = np.rint(a * 255).astype(np.uint8)
    h, w = a8.shape[:2]
    raw = b''.join(b'\x00' + a8[y].tobytes() for y in range(h))

    def chunk(t, d):
        c = struct.pack('>I', len(d)) + t + d
        return c + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    png = b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) \
        + chunk(b'IDAT', zlib.compress(raw, 9)) + chunk(b'IEND', b'')
    Path(path).write_bytes(png)


def make_blender_images(look):
    """Creates the four bpy images (packed) and writes the PNGs. Returns (wardrobe_base, wardrobe_orm, trim_base, trim_orm)."""
    import bpy
    out = {}
    for name, (base, orm) in (('palette', build_wardrobe_arrays(look)), ('chassis_trim', build_trim_arrays())):
        for suffix, arr, space, srgb in (('base', base, 'sRGB', True), ('orm', orm, 'Non-Color', False)):
            fname = f'{name}_{suffix}'
            png = KIT_DIR / f'{fname}.png'
            save_png(png, arr, srgb)
            # Blender wants rows bottom-up and float values in the image's own colourspace.
            h, w = arr.shape[:2]
            disp = arr[::-1]
            if srgb:        # arr is linear; Blender converts sRGB-tagged pixels itself, so feed display values
                disp = np.where(disp <= 0.0031308, disp * 12.92, 1.055 * np.power(np.maximum(disp, 1e-9), 1 / 2.4) - 0.055)
            old = bpy.data.images.get(fname)
            if old:
                bpy.data.images.remove(old)
            img = bpy.data.images.new(fname, w, h, alpha=False, float_buffer=False)
            img.colorspace_settings.name = space
            rgba = np.concatenate([np.clip(disp, 0, 1), np.ones((h, w, 1), np.float32)], -1).astype(np.float32)
            img.pixels.foreach_set(rgba.ravel())
            img.update()
            img.pack()
            out[fname] = img
    return out['palette_base'], out['palette_orm'], out['chassis_trim_base'], out['chassis_trim_orm']


def palette_material(name, base_img, orm_img, vertex_ao=False):
    """One Principled material that reads colour from base_img and roughness/metalness from orm_img G/B."""
    import bpy
    m = bpy.data.materials.get(name) or bpy.data.materials.new(name)
    m.use_nodes = True
    nt = m.node_tree
    for n in list(nt.nodes):
        if n.type != 'OUTPUT_MATERIAL':
            nt.nodes.remove(n)
    out = nt.nodes['Material Output']
    b = nt.nodes.new('ShaderNodeBsdfPrincipled')
    nt.links.new(b.outputs['BSDF'], out.inputs['Surface'])
    t = nt.nodes.new('ShaderNodeTexImage'); t.image = base_img; t.interpolation = 'Closest'
    if vertex_ao:
        vc = nt.nodes.new('ShaderNodeVertexColor')
        vc.layer_name = 'Col'
        mx = nt.nodes.new('ShaderNodeMix')
        mx.data_type, mx.blend_type = 'RGBA', 'MULTIPLY'
        mx.inputs['Factor'].default_value = 1.0
        nt.links.new(t.outputs['Color'], mx.inputs['A'])
        nt.links.new(vc.outputs['Color'], mx.inputs['B'])
        nt.links.new(mx.outputs['Result'], b.inputs['Base Color'])
    else:
        nt.links.new(t.outputs['Color'], b.inputs['Base Color'])
    t2 = nt.nodes.new('ShaderNodeTexImage'); t2.image = orm_img; t2.interpolation = 'Closest'
    sep = nt.nodes.new('ShaderNodeSeparateColor')
    nt.links.new(t2.outputs['Color'], sep.inputs['Color'])
    nt.links.new(sep.outputs['Green'], b.inputs['Roughness'])
    nt.links.new(sep.outputs['Blue'], b.inputs['Metallic'])
    m.use_backface_culling = False
    return m


if __name__ == '__main__':
    look = load_look()
    print('look source:', look['source'], look['path'])


# ------------------------------------------------------------------------------------------------ colour guardrails
def hsv(h):
    import colorsys
    r, g, b = hex_rgb(h)
    hh, ss, vv = colorsys.rgb_to_hsv(r, g, b)
    return hh * 360.0, ss, vv


def rel_lum(h):
    r, g, b = srgb_to_linear(hex_rgb(h))
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def contrast(a, b):
    la, lb = rel_lum(a), rel_lum(b)
    hi, lo = max(la, lb), min(la, lb)
    return (hi + 0.05) / (lo + 0.05)


def hue_dist(a, b):
    d = abs(a - b) % 360
    return min(d, 360 - d)


STATE_HEX = {'amber': '#FFB347', 'cyan': '#00D5FF', 'red': '#FF5D5D', 'idle': '#8A94A6'}


def check_guardrails(look):
    """The owner-feedback guardrails, as numbers. 'reads as a state colour' needs real chroma: S >= 0.35 and V >= 0.35."""
    out = {'optic': {}, 'garmentBands': {}, 'enamelVsState': {}, 'clothCeramicContrast': {}, 'fail': [], 'flags': []}
    sh = {k: hsv(v)[0] for k, v in STATE_HEX.items() if k != 'idle'}
    for a in ROSTER:
        r = look['agents'][a]
        h, s, v = hsv(r['optic_hue'])
        dists = {k: round(hue_dist(h, x), 1) for k, x in sh.items()}
        out['optic'][a] = {'hue': round(h, 1), 'sat': round(s, 2), 'distToAmberCyanRed': dists}
        if min(dists.values()) < 20:
            (out['flags'] if s < 0.25 else out['fail']).append(f'{a}: optic hue {h:.0f} is {min(dists.values()):.0f} deg from a state hue (sat {s:.2f})')
        bands = {}
        for name, hx in (('cloth1', r['cloth'][0]), ('cloth2', r['cloth'][1]), ('accent', r.get('accent') or r['trim']), ('ceramic', r['ceramic'])):
            hh, ss, vv = hsv(hx)
            in_amber, in_cyan = 25 <= hh <= 45, 180 <= hh <= 200
            reads = ss >= 0.35 and vv >= 0.35
            bands[name] = {'hex': hx, 'hue': round(hh, 1), 'sat': round(ss, 2), 'val': round(vv, 2), 'inAmberBand': in_amber, 'inCyanBand': in_cyan}
            if (in_amber or in_cyan) and reads and name in ('cloth1', 'cloth2'):
                out['fail'].append(f'{a}.{name} {hx} sits in a state band at hue {hh:.0f} with chroma')
            elif (in_amber or in_cyan) and reads:
                out['flags'].append(f'{a}.{name} {hx} (small accent) hue {hh:.0f} is in a state band')
        out['garmentBands'][a] = bands
        for sname, shx in STATE_HEX.items():
            for fld, hx in (('trim', r['trim']), ('metal', r['metal']['color']), ('accent', r.get('accent') or r['trim']), ('cloth1', r['cloth'][0])):
                if hx.upper() == shx.upper():
                    out['fail'].append(f'{a}.{fld} equals state hex {shx}')
        c = contrast(r['cloth'][0], r['ceramic'])
        out['clothCeramicContrast'][a] = round(c, 2)
        if c < 2.5 and a not in ('henry', 'council'):
            out['fail'].append(f'{a}: cloth/ceramic contrast {c:.2f} < 2.5')
    dom = {}
    try:
        dom = json.loads(OVERLAY_FILES[COLOR].read_text()).get('dominant', {})
    except Exception:
        dom = {'henry': 'cloth2'}
    src = lambda a: {'cloth1': look['agents'][a]['cloth'][0], 'cloth2': look['agents'][a]['cloth'][1], 'accent': look['agents'][a].get('accent') or look['agents'][a]['trim']}[{'cloth2': 'cloth2', 'accent': 'accent'}.get(dom.get(a), 'cloth1')]
    hues = {a: round(hsv(src(a))[0], 1) for a in ROSTER}
    out['dominantHues'] = hues
    order = sorted(ROSTER, key=lambda a: hues[a])
    gaps = {f'{order[i]}|{order[(i + 1) % 12]}': round(hue_dist(hues[order[i]], hues[order[(i + 1) % 12]]), 1) for i in range(12)}
    out['neighbourGaps'] = gaps
    out['minNeighbourGap'] = min(gaps.values())
    for k, v in gaps.items():
        if v < 20:
            out['fail'].append(f'dominant hues too close: {k} {v} deg')
    out['ok'] = not out['fail']
    return out
