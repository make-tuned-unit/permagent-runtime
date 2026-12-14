"""Validator for the agents kit v4. Reads the EXPORTED GLB (JSON + BIN chunks, numpy only), not the Blender scene.

    Blender -b --factory-startup -P validate_agents_v4.py -- path/to/agents-v4-preview.glb [agents,comma,separated]

Asserts: node contract (`robot` identity root whose only children are the five pivots plus the three root meshes),
legacy pivot positions, exactly 14 chassis parts with one material each and the right material prefixes, chassis
triangle budgets (head 4000, root 3000, arm 1500, leg 1000, total 12000), wardrobe node contract
(`wardrobe.<id>` > `<id>.<pivot>.cast|detail`), per-agent triangle and cast budgets (spec 3), the shared
`Wardrobe • palette` material, POSITION/NORMAL/TEXCOORD_0/_LIGHT on every wardrobe mesh, UVs at palette cell centres
with the PIXEL under each UV read back from the embedded texture and compared with the look's hex, `_LIGHT` in
{0, 1, 2} with at least one state seam and one working light per agent, and hem clearance against the swept leg
volume (theta +-0.27 rad). Signature metrics (top y, half width after proportions) are reported against Appendix B.
"""
import json
import math
import struct
import sys
import zlib
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import palette_v4 as pal                                  # noqa: E402

PIVOT_POS = {'Head': (0, 1.45, 0), 'Arm.L': (-0.27, 1.07, 0), 'Arm.R': (0.27, 1.07, 0),
             'Leg.L': (-0.125, 0.68, 0), 'Leg.R': (0.125, 0.68, 0)}
CHASSIS_PARTS = ['robot_Ceramic', 'robot_Trim', 'robot_StateLight', 'Head_Ceramic', 'Head_Trim', 'Head_Faceplate',
                 'Arm.L_Ceramic', 'Arm.L_Trim', 'Arm.R_Ceramic', 'Arm.R_Trim', 'Leg.L_Ceramic', 'Leg.L_Trim',
                 'Leg.R_Ceramic', 'Leg.R_Trim']
MAT_PREFIX = {'Ceramic': 'Ceramic', 'Trim': 'Trim', 'Faceplate': 'Faceplate', 'StateLight': 'StateLight'}
CHASSIS_BUDGET = {'Head': 4000, 'robot': 3000, 'Arm.L': 1500, 'Arm.R': 1500, 'Leg.L': 1000, 'Leg.R': 1000}
CHASSIS_TOTAL = 12000
# spec section 3 / 6: (total, cast)
AGENT_BUDGET = {'henry': (4500, 3400), 'librarian': (4500, 3600), 'reader': (3000, 2200), 'watcher': (3000, 2300), 'steward': (3500, 2600),
                'strix': (4000, 3200), 'financier': (3500, 2700), 'forecaster': (4500, 3500), 'council': (3500, 2800), 'polybot': (3500, 2800),
                'picker': (3500, 2600), 'growth_measurement': (3500, 2500)}
SHARED_MATERIAL = 'Wardrobe • palette'
THETA = 0.27
LEG_R = 0.095
COMP = {5120: np.int8, 5121: np.uint8, 5122: np.int16, 5123: np.uint16, 5125: np.uint32, 5126: np.float32}
NCOMP = {'SCALAR': 1, 'VEC2': 2, 'VEC3': 3, 'VEC4': 4, 'MAT4': 16}


# ------------------------------------------------------------------------------------------------ GLB io
def load_glb(path):
    data = Path(path).read_bytes()
    magic, ver, ln = struct.unpack_from('<III', data, 0)
    assert magic == 0x46546C67, 'not a GLB'
    off, js, binc = 12, None, b''
    while off < ln:
        clen, ctype = struct.unpack_from('<II', data, off)
        body = data[off + 8: off + 8 + clen]
        if ctype == 0x4E4F534A:
            js = json.loads(body)
        elif ctype == 0x004E4942:
            binc = body
        off += 8 + clen
    return js, binc


def accessor(gl, binc, idx):
    a = gl['accessors'][idx]
    bv = gl['bufferViews'][a['bufferView']]
    dt = np.dtype(COMP[a['componentType']])
    n = NCOMP[a['type']]
    start = bv.get('byteOffset', 0) + a.get('byteOffset', 0)
    stride = bv.get('byteStride') or dt.itemsize * n
    arr = np.ndarray((a['count'], n), dtype=dt, buffer=binc, offset=start, strides=(stride, dt.itemsize))
    return np.array(arr)


def decode_png(raw):
    assert raw[:8] == b'\x89PNG\r\n\x1a\n'
    off, idat, w = 8, b'', 0
    while off < len(raw):
        ln, t = struct.unpack_from('>I4s', raw, off)
        body = raw[off + 8: off + 8 + ln]
        if t == b'IHDR':
            w, h, bd, ct = struct.unpack_from('>IIBB', body)
            assert bd == 8 and ct in (2, 6), (bd, ct)
        elif t == b'IDAT':
            idat += body
        off += 12 + ln
    ch = 3 if ct == 2 else 4
    data = zlib.decompress(idat)
    stride = w * ch
    out = np.zeros((h, stride), np.uint8)
    prev = np.zeros(stride, np.int32)
    p = 0
    for y in range(h):
        f = data[p]
        row = np.frombuffer(data, np.uint8, stride, p + 1).astype(np.int32)
        p += 1 + stride
        if f == 0:
            cur = row
        elif f == 1:
            cur = row.copy()
            for i in range(ch, stride):
                cur[i] = (cur[i] + cur[i - ch]) & 255
        elif f == 2:
            cur = (row + prev) & 255
        elif f == 3:
            cur = row.copy()
            for i in range(stride):
                left = cur[i - ch] if i >= ch else 0
                cur[i] = (cur[i] + ((left + prev[i]) >> 1)) & 255
        else:
            cur = row.copy()
            for i in range(stride):
                a = cur[i - ch] if i >= ch else 0
                b = prev[i]
                c = prev[i - ch] if i >= ch else 0
                pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                cur[i] = (cur[i] + pr) & 255
        out[y] = cur
        prev = cur
    return out.reshape(h, w, ch)


def image_bytes(gl, binc, tex_index):
    img = gl['images'][gl['textures'][tex_index]['source']]
    bv = gl['bufferViews'][img['bufferView']]
    s = bv.get('byteOffset', 0)
    return binc[s: s + bv['byteLength']]


def node_world(gl):
    nodes = gl['nodes']
    parent = {}
    for i, n in enumerate(nodes):
        for c in n.get('children', []):
            parent[c] = i
    mats = {}

    def local(n):
        if 'matrix' in n:
            return np.array(n['matrix'], float).reshape(4, 4).T
        t = np.array(n.get('translation', [0, 0, 0]), float)
        q = np.array(n.get('rotation', [0, 0, 0, 1]), float)
        s = np.array(n.get('scale', [1, 1, 1]), float)
        x, y, z, w = q
        R = np.array([[1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
                      [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
                      [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)]])
        M = np.eye(4)
        M[:3, :3] = R * s
        M[:3, 3] = t
        return M

    def world(i):
        if i in mats:
            return mats[i]
        M = local(nodes[i])
        if i in parent:
            M = world(parent[i]) @ M
        mats[i] = M
        return M
    return parent, world


def prim_info(gl, binc, mesh_idx):
    m = gl['meshes'][mesh_idx]
    assert len(m['primitives']) == 1, f"mesh {m.get('name')} has {len(m['primitives'])} primitives"
    p = m['primitives'][0]
    pos = accessor(gl, binc, p['attributes']['POSITION'])
    tris = (gl['accessors'][p['indices']]['count'] if 'indices' in p else len(pos)) // 3
    return p, pos, tris


# ------------------------------------------------------------------------------------------------ checks
def seg_dist(P, a, b):
    ab = b - a
    t = np.clip(((P - a) @ ab) / (ab @ ab), 0, 1)
    return np.linalg.norm(P - (a + t[:, None] * ab), axis=1)


def swept_clearance(P):
    """P: (n,3) glTF-space points. Returns the min distance of each point to the swept leg capsules (both legs)."""
    best = np.full(len(P), 9.0)
    for hx in (-0.125, 0.125):
        hip = np.array([hx, 0.68, 0.0])
        pts = [np.array([hx, 0.10, 0.03]), np.array([hx, 0.07, 0.19]), np.array([hx, 0.07, -0.05])]
        for th in np.linspace(-THETA, THETA, 9):
            c, s = math.cos(th), math.sin(th)
            R = np.array([[1, 0, 0], [0, c, -s], [0, s, c]])
            q = [hip + R @ (p - hip) for p in pts]
            for a, b in ((hip, q[0]), (q[0], q[1]), (q[0], q[2])):
                best = np.minimum(best, seg_dist(P, a, b))
    return best


def validate_glb(path, look, agents):
    errors, warnings = [], []
    gl, binc = load_glb(path)
    nodes = gl['nodes']
    byname = {}
    for i, n in enumerate(nodes):
        byname.setdefault(n.get('name'), []).append(i)
    parent, world = node_world(gl)
    rep = {'ok': False, 'errors': errors, 'warnings': warnings, 'agents': {}, 'hem': {}}
    E = lambda m: errors.append(m)

    # ---- chassis contract
    if 'robot' not in byname:
        E('no node named robot')
        return rep
    r = byname['robot'][0]
    rn = nodes[r]
    if any(k in rn for k in ('rotation', 'scale', 'matrix')) and not (
            rn.get('rotation', [0, 0, 0, 1]) == [0, 0, 0, 1] and rn.get('scale', [1, 1, 1]) == [1, 1, 1]):
        E('robot root must have identity rotation and scale')
    kids = [nodes[c]['name'] for c in rn.get('children', [])]
    pivots = sorted(k for k in kids if k in PIVOT_POS)
    extra = sorted(k for k in kids if k not in PIVOT_POS and k not in CHASSIS_PARTS)
    if pivots != sorted(PIVOT_POS):
        E(f'robot children pivots {pivots} != {sorted(PIVOT_POS)}')
    if extra:
        E(f'unexpected direct children of robot: {extra}')
    for pv, pos in PIVOT_POS.items():
        if pv in byname:
            wp = world(byname[pv][0])[:3, 3]
            if np.abs(wp - np.array(pos)).max() > 1e-4:
                E(f'pivot {pv} at {wp.round(4).tolist()} != legacy {pos}')
    for bad in ('Forearm', 'Shin', 'Foot', 'Hand', 'Index', 'Middle', 'Ring', 'Little', 'Thumb'):
        if any(str(n.get('name', '')).startswith(bad) for n in nodes):
            E(f'additive pivot {bad}* must be flattened out of the kit')
    parts, by_pivot = {}, {}
    mat_of = {}
    for name in CHASSIS_PARTS:
        if name not in byname:
            E(f'missing chassis part {name}')
            continue
        i = byname[name][0]
        if 'mesh' not in nodes[i]:
            E(f'{name} is not a mesh')
            continue
        p, pos, tris = prim_info(gl, binc, nodes[i]['mesh'])
        parts[name] = tris
        pv = name.split('_')[0]
        by_pivot[pv] = by_pivot.get(pv, 0) + tris
        mname = gl['materials'][p['material']]['name']
        mat_of[name] = mname
        kind = name.split('_')[1]
        if not mname.startswith(MAT_PREFIX[kind]):
            E(f'{name} material {mname!r} lacks prefix {MAT_PREFIX[kind]}')
        par = parent.get(i)
        exp = r if pv == 'robot' else byname.get(pv, [None])[0]
        if par != exp:
            E(f'{name} must be a child of {"robot" if pv == "robot" else pv}')
    mesh_nodes_under_robot = [n for n in range(len(nodes)) if 'mesh' in nodes[n] and _under(parent, n, r)]
    if len(mesh_nodes_under_robot) != 14:
        E(f'chassis has {len(mesh_nodes_under_robot)} mesh parts, expected exactly 14')
    for pv, b in CHASSIS_BUDGET.items():
        if by_pivot.get(pv, 0) > b:
            E(f'chassis {pv} {by_pivot.get(pv)} tris > budget {b}')
    total = sum(parts.values())
    if total > CHASSIS_TOTAL:
        E(f'chassis {total} tris > {CHASSIS_TOTAL}')
    rep['chassis'] = {'partCount': len(mesh_nodes_under_robot), 'parts': parts, 'byPivot': by_pivot, 'trianglesTotal': total,
                      'pivots': {k: world(byname[k][0])[:3, 3].round(4).tolist() for k in PIVOT_POS if k in byname},
                      'materials': mat_of}

    # ---- wardrobes
    base_png = orm_png = None
    cells = pal.wardrobe_cells(look)
    for a in agents:
        wname = f'wardrobe.{a}'
        if wname not in byname:
            E(f'missing {wname}')
            continue
        wi = byname[wname][0]
        if parent.get(wi) is not None:
            E(f'{wname} must be a root node')
        row = pal.ROSTER.index(a)
        res = {'meshes': {}, 'triangles': 0, 'cast': 0, 'detail': 0}
        allpos, frontpos = [], []
        lights = {1: 0, 2: 0}
        for c in nodes[wi].get('children', []):
            nd = nodes[c]
            nm = nd.get('name', '')
            parts_ = nm.split('.')
            if 'mesh' not in nd:
                E(f'{wname} child {nm} is not a mesh')
                continue
            tier = parts_[-1]
            pv = '.'.join(parts_[1:-1])
            if parts_[0] != a or tier not in ('cast', 'detail') or pv not in ('root', 'Head', 'Arm.L', 'Arm.R', 'Leg.L', 'Leg.R', 'Loupe', 'Diptych'):
                E(f'bad wardrobe node name {nm}')
                continue
            p, pos, tris = prim_info(gl, binc, nd['mesh'])
            res['meshes'][nm] = tris
            res['triangles'] += tris
            res[tier] += tris
            att = p['attributes']
            for k in ('POSITION', 'NORMAL', 'TEXCOORD_0', '_LIGHT', 'COLOR_0'):
                if k not in att:
                    E(f'{nm} lacks {k}')
            mname = gl['materials'][p['material']]['name']
            if mname != SHARED_MATERIAL:
                E(f'{nm} material {mname!r} != {SHARED_MATERIAL!r}')
            W = world(c)
            wp = (np.c_[pos, np.ones(len(pos))] @ W.T)[:, :3]
            allpos.append((wp, tier, pv))
            if 'COLOR_0' in att:
                cv = accessor(gl, binc, att['COLOR_0'])
                if cv.dtype != np.float32:
                    cv = cv.astype(np.float32) / np.iinfo(cv.dtype).max
                res.setdefault('_ao', []).append(cv[:, :3].mean(1))
            if '_LIGHT' in att:
                lv = accessor(gl, binc, att['_LIGHT'])[:, 0]
                if not np.isin(lv, [0, 1, 2]).all():
                    E(f'{nm} _LIGHT values outside {{0,1,2}}')
                lights[1] += int((lv == 1).sum())
                lights[2] += int((lv == 2).sum())
            if 'TEXCOORD_0' in att:
                uv = accessor(gl, binc, att['TEXCOORD_0'])
                if base_png is None:
                    mat = gl['materials'][p['material']]['pbrMetallicRoughness']
                    base_png = decode_png(image_bytes(gl, binc, mat['baseColorTexture']['index']))
                    orm_png = decode_png(image_bytes(gl, binc, mat['metallicRoughnessTexture']['index']))
                    if base_png.shape[:2] != (128, 128):
                        E(f'palette is {base_png.shape[:2]}, expected 128x128')
                col = np.floor(uv[:, 0] * 128 / 16 + 1e-4).astype(int)
                rw = np.floor(uv[:, 1] * 128 / 8 + 1e-4).astype(int)
                cu = (col * 16 + 8) / 128.0
                cv = (rw * 8 + 4) / 128.0
                if np.abs(uv[:, 0] - cu).max() > 2e-3 or np.abs(uv[:, 1] - cv).max() > 2e-3:
                    E(f'{nm} has UVs that are not palette cell centres')
                if not np.isin(rw, [row, pal.NEUTRAL_ROW]).all():
                    E(f'{nm} samples palette rows {sorted(set(rw.tolist()))} (agent row {row}, neutrals 12)')
                for (cc, rr) in sorted(set(zip(col.tolist(), rw.tolist()))):
                    exp = cells.get((rr, cc))
                    if exp is None:
                        E(f'{nm} samples undefined palette cell ({cc},{rr})')
                        continue
                    rgb8 = np.array([_srgb8(x) for x in exp[0]])
                    got = base_png[rr * 8 + 4, cc * 16 + 8][:3]
                    if np.abs(got.astype(int) - rgb8).max() > 2:
                        E(f'{nm} cell ({cc},{rr}) pixel {got.tolist()} != expected {rgb8.tolist()}')
                    o = orm_png[rr * 8 + 4, cc * 16 + 8][:3].astype(int)
                    if abs(o[1] - round(exp[1] * 255)) > 2 or abs(o[2] - round(exp[2] * 255)) > 2:
                        E(f'{nm} cell ({cc},{rr}) ORM {o.tolist()} != rough/metal {exp[1]:.2f}/{exp[2]:.2f}')
        if lights[1] == 0:
            E(f'{a}: no _LIGHT = 1 (state seam or gem) vertices')
        if lights[2] == 0:
            E(f'{a}: no _LIGHT = 2 (working light) vertices')
        bt, bc = AGENT_BUDGET.get(a, (None, None))
        if bt and res['triangles'] > bt:
            E(f'{a}: {res["triangles"]} tris > budget {bt}')
        if bc and res['cast'] > bc:
            E(f'{a}: cast {res["cast"]} tris > cast budget {bc}')
        ao = np.concatenate(res.pop('_ao')) if res.get('_ao') else np.array([1.0])
        res['ao'] = {'mean': round(float(ao.mean()), 3), 'min': round(float(ao.min()), 3), 'shareBelow0.8': round(float((ao < 0.8).mean()), 3)}
        res['budget'] = {'total': bt, 'cast': bc}
        res['lightVertices'] = lights
        # ---- hem clearance + signature
        if allpos:
            P = np.concatenate([p for p, _, _ in allpos])
            low = P[P[:, 1] < 0.62]
            front = low[low[:, 2] >= -0.04]
            back = low[low[:, 2] < -0.04]
            cl = swept_clearance(front) if len(front) else np.array([9.0])
            clb = swept_clearance(back) if len(back) else np.array([9.0])
            fz = P[(P[:, 2] >= 0.03) & (np.abs(P[:, 0]) <= 0.25)]      # in front of the legs and their stride
            front_min_y = float(fz[:, 1].min()) if len(fz) else None
            rep['hem'][a] = {'frontMinY': None if front_min_y is None else round(front_min_y, 3),
                             'sweptClearanceFrontSide': round(float(cl.min()), 4),
                             'sweptClearanceBackInfo': round(float(clb.min()), 4),
                             'lowestAnyY': round(float(P[:, 1].min()), 3)}
            if front_min_y is not None and front_min_y < 0.30 - 1e-3:
                E(f'{a}: a vertex in front of the legs ends at y {front_min_y:.3f} < 0.30 (hem clearance rule)')
            if cl.min() < LEG_R - 0.02:
                E(f'{a}: garment vertex {cl.min():.3f} m from the swept leg axis (< {LEG_R - 0.02:.3f}): clips the gait')
            elif cl.min() < LEG_R:
                warnings.append(f'{a}: garment within {cl.min():.3f} m of the swept leg axis (leg radius {LEG_R})')
            # signature: add the chassis extents
            ch = []
            for name in CHASSIS_PARTS:
                i = byname[name][0]
                _, pos, _ = prim_info(gl, binc, nodes[i]['mesh'])
                ch.append((np.c_[pos, np.ones(len(pos))] @ world(i).T)[:, :3])
            allp = np.concatenate([P] + ch)
            prop = look['agents'][a]['proportions']
            top = float(allp[:, 1].max()) * prop[1]
            half = float(np.abs(allp[:, 0]).max()) * prop[0]
            sig = look['silhouette'].get(a)
            res['signature'] = {'topY': round(top, 3), 'halfWidth': round(half, 3),
                                'appendixB': list(sig) if sig else None}
            if sig and abs(top - sig[0]) > 0.06:
                warnings.append(f'{a}: signatureTopY {top:.3f} vs Appendix B {sig[0]} (feed the real value back to agentLook)')
            if sig and abs(half - sig[1]) > 0.06:
                warnings.append(f'{a}: halfWidth {half:.3f} vs Appendix B {sig[1]} (feed the real value back to agentLook)')
        rep['agents'][a] = res
    rep['ok'] = not errors
    return rep


def _under(parent, n, root):
    while n in parent:
        n = parent[n]
        if n == root:
            return True
    return False


def _srgb8(c):
    v = 12.92 * c if c <= 0.0031308 else 1.055 * (max(c, 1e-9) ** (1 / 2.4)) - 0.055
    return int(round(min(max(v, 0.0), 1.0) * 255))


if __name__ == '__main__':
    pal.COLOR = 'v2' if 'v2' in sys.argv else pal.COLOR
    argv = sys.argv[sys.argv.index('--') + 1:] if '--' in sys.argv else sys.argv[1:]
    glb = argv[0] if argv else str(HERE.parent / 'agents-v4-preview.glb')
    agents = argv[1].split(',') if len(argv) > 1 else ['henry', 'librarian', 'strix', 'polybot']
    rp = validate_glb(glb, pal.load_look(), agents)
    print(json.dumps({k: v for k, v in rp.items() if k != 'agents'}, indent=1))
    for a, d in rp['agents'].items():
        print(a, {k: d[k] for k in ('triangles', 'cast', 'detail', 'budget', 'lightVertices', 'signature') if k in d})
    print('VALIDATION', 'OK' if rp['ok'] else 'FAILED')
    sys.exit(0 if rp['ok'] else 2)
