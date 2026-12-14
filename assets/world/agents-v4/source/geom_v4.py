"""Shared geometry helpers for the agents kit v4 (bmesh only, deterministic, no modifiers).

Coordinates: Blender space, metres, +Z up, the agent faces -Y (the glTF exporter turns this into +Y up / +Z forward).
The design spec is written in (x, up, forward). `P(x, up, fwd)` converts a spec point to Blender.
Primitives (rbox, ellipsoid, lathe, tube, torus, superquadric, path_tube ...) come from the repo's `detail_lib`
(`scripts/blender/world_detail`), imported read-only.
"""
import math
import sys
from pathlib import Path

import bmesh
import bpy
from mathutils import Euler, Matrix, Vector

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
sys.path.insert(0, str(REPO / 'scripts' / 'blender' / 'world_detail'))
sys.path.insert(0, str(HERE))
import detail_lib as dl                                   # noqa: E402

TAU = math.tau
SLOT_NEUTRAL0 = 8          # 8 leather, 9 vellum, 10 graphite, 11 glass (palette row 12)


def P(x, up, fwd):
    """Spec point (x, y up, z forward) to Blender space."""
    return (x, -fwd, up)


def lerp(a, b, t):
    return a + (b - a) * t


def smoothstep(e0, e1, x):
    t = max(0.0, min(1.0, (x - e0) / (e1 - e0)))
    return t * t * (3 - 2 * t)


def new_bm():
    return bmesh.new()


def merge_into(dst, src):
    """Copy src's geometry into dst (keeps the 'slot' face layer and 'light' vertex layer when present)."""
    me = bpy.data.meshes.new('tmp')
    src.to_mesh(me)
    sl = src.faces.layers.int.get('slot')
    lt = src.verts.layers.float.get('light')
    slots = [f[sl] for f in src.faces] if sl else None
    lights = [v[lt] for v in src.verts] if lt else None
    base_v, base_f = len(dst.verts), len(dst.faces)
    dst.from_mesh(me)
    bpy.data.meshes.remove(me)
    dst.verts.ensure_lookup_table()
    dst.faces.ensure_lookup_table()
    if slots is not None:
        dl_ = dst.faces.layers.int.get('slot') or dst.faces.layers.int.new('slot')
        for k, s in enumerate(slots):
            dst.faces[base_f + k][dl_] = s
    if lights is not None:
        dl2 = dst.verts.layers.float.get('light') or dst.verts.layers.float.new('light')
        for k, s in enumerate(lights):
            dst.verts[base_v + k][dl2] = s
    return dst


# ----------------------------------------------------------------------------------------------- sheets
def grid_points(fn, nu, nv):
    """fn(u, v) with u, v in [0, 1] -> Vector. Returns [[Vector]] indexed [i][j], i in 0..nu, j in 0..nv."""
    return [[Vector(fn(i / nu, j / nv)) for j in range(nv + 1)] for i in range(nu + 1)]


def _vertex_normals(G, wrap_u, flip):
    nu, nv = len(G) - 1, len(G[0]) - 1
    out = []
    for i in range(nu + 1):
        row = []
        for j in range(nv + 1):
            i0, i1 = (i - 1) % nu if wrap_u else max(i - 1, 0), (i + 1) % nu if wrap_u else min(i + 1, nu)
            j0, j1 = max(j - 1, 0), min(j + 1, nv)
            du = G[i1][j] - G[i0][j]
            dv = G[i][j1] - G[i][j0]
            n = du.cross(dv)
            if n.length < 1e-12:
                n = Vector((0, 0, 1))
            n.normalize()
            row.append(-n if flip else n)
        out.append(row)
    return out


def sheet(G, thickness, outer=1, inner=2, rim=2, wrap_u=False, flip=False, rims='uv', offset=0.0, light=None):
    """A closed thick cloth/plate from a point grid. Faces: outer skin, inner skin, rim strips on the open edges.

    G[i][j]: i along u (columns), j along v (rows). The outer side is along cross(du, dv) (reverse with flip).
    `outer` / `inner` can be an int slot or fn(i, j) -> slot (cell index of the quad). `offset` shifts the whole
    sheet along its normal (positive = outward). `rims` selects which open edges get a strip:
    any of 'u0' 'u1' 'v0' 'v1' (u0 = first column edge, v1 = last row edge) or 'uv' for all open edges.
    """
    nu, nv = len(G) - 1, len(G[0]) - 1
    N = _vertex_normals(G, wrap_u, flip)
    h = thickness / 2.0
    bm = bmesh.new()
    sl = bm.faces.layers.int.new('slot')
    lt = bm.verts.layers.float.new('light')
    O = [[bm.verts.new(G[i][j] + N[i][j] * (offset + h)) for j in range(nv + 1)] for i in range(nu + 1)]
    I = [[bm.verts.new(G[i][j] + N[i][j] * (offset - h)) for j in range(nv + 1)] for i in range(nu + 1)]
    if light is not None:
        for i in range(nu + 1):
            for j in range(nv + 1):
                v = light(i, j)
                O[i][j][lt] = v
                I[i][j][lt] = v
    pick = lambda s, i, j: s(i, j) if callable(s) else s
    for i in range(nu):
        i1 = i + 1
        for j in range(nv):
            f = bm.faces.new((O[i][j], O[i1][j], O[i1][j + 1], O[i][j + 1]))
            f[sl] = pick(outer, i, j)
            f.smooth = True
            g = bm.faces.new((I[i][j], I[i][j + 1], I[i1][j + 1], I[i1][j]))
            g[sl] = pick(inner, i, j)
            g.smooth = True
    want = set(rims)
    if 'uv' in want:
        want |= {'u0', 'u1', 'v0', 'v1'}
    if wrap_u:
        want -= {'u0', 'u1'}

    rimslot = (lambda e: rim.get(e, 2)) if isinstance(rim, dict) else (lambda e: rim)

    def strip(a_o, b_o, a_i, b_i, away, slot):
        # Quad a_o-b_o-b_i-a_i; make its normal point `away` from the sheet interior.
        pts = [a_o, b_o, b_i, a_i]
        n = (b_o.co - a_o.co).cross(a_i.co - a_o.co)
        if n.dot(away) < 0:
            pts = pts[::-1]
        try:
            f = bm.faces.new(pts)
            f[sl] = slot
            f.smooth = False
        except ValueError:
            pass
    for i in range(nu):
        if 'v0' in want:
            strip(O[i][0], O[i + 1][0], I[i][0], I[i + 1][0], -(G[i][1] - G[i][0]) if nv else Vector((0, 0, -1)), rimslot('v0'))
        if 'v1' in want:
            strip(O[i][nv], O[i + 1][nv], I[i][nv], I[i + 1][nv], (G[i][nv] - G[i][nv - 1]) if nv else Vector((0, 0, 1)), rimslot('v1'))
    for j in range(nv):
        if 'u0' in want:
            strip(O[0][j], O[0][j + 1], I[0][j], I[0][j + 1], -(G[1][j] - G[0][j]), rimslot('u0'))
        if 'u1' in want:
            strip(O[nu][j], O[nu][j + 1], I[nu][j], I[nu][j + 1], (G[nu][j] - G[nu - 1][j]), rimslot('u1'))
    bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-6)
    return bm


def set_face_slot(bm, slot):
    sl = bm.faces.layers.int.get('slot') or bm.faces.layers.int.new('slot')
    for f in bm.faces:
        f[sl] = slot
    return bm


def set_light(bm, value):
    lt = bm.verts.layers.float.get('light') or bm.verts.layers.float.new('light')
    for v in bm.verts:
        v[lt] = value
    return bm


def cap_shell(center, radii, theta_max, thickness, u=16, v=5, rot=(0, 0, 0), rim_slot=3, skin_slot=4):
    """A thick spherical-cap shell (pauldron plate, helmet dome): ellipsoid cap from the +Z pole down to theta_max."""
    def fn(a, b):
        ph = TAU * a
        th = theta_max * b
        return (math.sin(th) * math.cos(ph), math.sin(th) * math.sin(ph), math.cos(th))
    G = grid_points(fn, u, v)
    # collapse the pole row to one point so there are no degenerate quads
    bm = sheet(G, thickness, outer=skin_slot, inner=skin_slot, rim=rim_slot, wrap_u=False, rims='v1', flip=True)
    # u-seam: close the ring (first and last column coincide in space; remove_doubles merges them)
    M = Matrix.Translation(Vector(center)) @ Euler(rot, 'XYZ').to_matrix().to_4x4() @ Matrix.Diagonal((*radii, 1))
    bmesh.ops.transform(bm, matrix=M, verts=bm.verts)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    return bm


# ----------------------------------------------------------------------------------------------- wardrobe
class Wardrobe:
    """Accumulates one agent's garments, headwear and props per (pivot, tier) and compiles them to meshes.

    Faces carry a palette slot (0..7 per-agent, 8..11 shared neutrals); vertices carry `_LIGHT` (0, 1 or 2).
    Every vertex is in agent rest space (proportions 1), which is what the runtime's rigid skin binding expects.
    """
    PIVOTS = ('root', 'Head', 'Arm.L', 'Arm.R', 'Leg.L', 'Leg.R', 'Loupe', 'Diptych')

    def __init__(self, agent, palette_mod, material):
        self.agent, self.pal, self.material = agent, palette_mod, material
        self.b = {}                      # (pivot, tier) -> (verts, faces, slots, lights)

    def add(self, pivot, tier, bm, slot=1, light=0.0, free=True):
        assert pivot in self.PIVOTS and tier in ('cast', 'detail'), (pivot, tier)
        verts, faces, slots, lights = self.b.setdefault((pivot, tier), ([], [], [], []))
        sl = bm.faces.layers.int.get('slot')
        lt = bm.verts.layers.float.get('light')
        idx = {}
        base = len(verts)
        for k, v in enumerate(bm.verts):
            idx[v.index] = base + k
            verts.append(tuple(v.co))
            lights.append(v[lt] if lt else light)
        for f in bm.faces:
            faces.append([idx[v.index] for v in f.verts])
            s = f[sl] if sl else slot
            slots.append(s)
        if free:
            bm.free()

    def uv(self, slot):
        if slot >= SLOT_NEUTRAL0:
            return self.pal.neutral_uv(self.pal.NEUTRALS[slot - SLOT_NEUTRAL0])
        return self.pal.uv_for(self.agent, slot)

    def compile(self, parent_obj):
        out = []
        for (pivot, tier), (verts, faces, slots, lights) in sorted(self.b.items()):
            name = f'{self.agent}.{pivot}.{tier}'
            me = bpy.data.meshes.new(name)
            me.from_pydata(verts, [], faces)
            me.update()
            uvl = me.uv_layers.new(name='UVMap')
            for p, s in zip(me.polygons, slots):
                u, v = self.uv(s)
                for li in p.loop_indices:
                    uvl.data[li].uv = (u, v)
            att = me.attributes.new('_LIGHT', 'FLOAT', 'POINT')
            att.data.foreach_set('value', lights)
            for p in me.polygons:
                p.use_smooth = True
            me.set_sharp_from_angle(angle=math.radians(38))
            me.materials.append(self.material)
            o = bpy.data.objects.new(name, me)
            bpy.context.scene.collection.objects.link(o)
            o.parent = parent_obj
            o.matrix_parent_inverse = Matrix.Identity(4)
            out.append(o)
        return out

    def triangles(self):
        res = {'cast': 0, 'detail': 0}
        for (pivot, tier), (verts, faces, slots, lights) in self.b.items():
            res[tier] += sum(len(f) - 2 for f in faces)
        return res


def tri_count(obj):
    return sum(len(p.vertices) - 2 for p in obj.data.polygons)


def head_radius(z, off=0.0):
    """Head ellipsoid cross-section (rx, ry) at world z (centre 1.47, radii .312 / .268 / .292), plus an offset."""
    dz = (z - 1.47) / 0.292
    k = math.sqrt(max(0.0, 1 - dz * dz))
    return 0.312 * k + off, 0.268 * k + off


def torso_radius(z, off=0.0):
    """Torso ellipsoid cross-section (rx, ry) at world z (centre .90, radii .24 / .178 / .296)."""
    dz = (z - 0.90) / 0.296
    k = math.sqrt(max(0.0, 1 - dz * dz))
    return 0.24 * k + off, 0.178 * k + off


def boolean_diff(a_bm, cutters):
    """Exact-boolean difference of a_bm minus each bmesh in cutters, evaluated through the depsgraph. Returns a new bmesh."""
    def to_obj(bm, name):
        me = bpy.data.meshes.new(name)
        bm.to_mesh(me)
        o = bpy.data.objects.new(name, me)
        bpy.context.scene.collection.objects.link(o)
        return o
    a = to_obj(a_bm, 'bool_a')
    tmp = [to_obj(c, f'bool_c{k}') for k, c in enumerate(cutters)]
    for k, c in enumerate(tmp):
        md = a.modifiers.new(f'd{k}', 'BOOLEAN')
        md.operation = 'DIFFERENCE'
        md.object = c
        md.solver = 'EXACT'
        c.hide_set(True)
    bpy.context.view_layer.update()
    dg = bpy.context.evaluated_depsgraph_get()
    me_eval = bpy.data.meshes.new_from_object(a.evaluated_get(dg))
    out = bmesh.new()
    out.from_mesh(me_eval)
    bpy.data.meshes.remove(me_eval)
    for o in [a] + tmp:
        me = o.data
        bpy.data.objects.remove(o)
        bpy.data.meshes.remove(me)
    return out


def swept_blade(base, d, length, wid, dep, a_fn, b_fn, bend=(0, 0, 0), rows=7, n=8, slot_fn=lambda v: 1):
    """A tapering elliptical solid swept along d (feather, tuft, horn). a_fn(v) / b_fn(v): half extents along wid / dep.
    The base ring is left open (it sits inside the shell it grows from); the tip closes to a point."""
    bm = bmesh.new()
    sl = bm.faces.layers.int.new('slot')
    bm.verts.layers.float.new('light')
    base, d, wid, dep, bend = Vector(base), Vector(d), Vector(wid), Vector(dep), Vector(bend)
    rings = []
    for r in range(rows + 1):
        v = r / rows
        c = base + d * (length * v) + bend * (v * v)
        a, b = a_fn(v), b_fn(v)
        if r == rows:
            rings.append([bm.verts.new(c)])
        else:
            rings.append([bm.verts.new(c + wid * a * math.cos(TAU * j / n) + dep * b * math.sin(TAU * j / n)) for j in range(n)])
    for r in range(rows):
        A, B = rings[r], rings[r + 1]
        s = slot_fn((r + 0.5) / rows)
        for j in range(n):
            j1 = (j + 1) % n
            f = bm.faces.new((A[j], A[j1], B[j1], B[j]) if len(B) > 1 else (A[j], A[j1], B[0]))
            f[sl] = s
            f.smooth = True
    cen = sum((v.co for v in bm.verts), Vector()) / len(bm.verts)
    score = sum(1 if (f.calc_center_median() - cen).dot(f.normal) > 0 else -1 for f in bm.faces)
    if score < 0:
        bmesh.ops.reverse_faces(bm, faces=bm.faces)
    return bm


def drape(phi0, phi1, nu, gs, GT, RX, RY, zt, zh, thick=0.01, outer=1, inner=2, rim=2, pleat=None, flare=0.0, xc=0.0, yc=0.0):
    """A thick cloak/robe/coat surface. phi is measured from the back (+y), positive toward +x; z falls from zt to zh(phi)
    along the node parameter gs; RX / RY are the half axes at the nodes GT. Normals point outward."""
    import numpy as _np
    nv = len(gs) - 1

    def fn(u, v):
        phi = phi0 + (phi1 - phi0) * u
        gg = gs[int(round(v * nv))]
        z = zt - (zt - zh(phi)) * gg
        k = 1 + flare * gg ** 3
        if pleat:
            k *= 1 + pleat(phi, gg)
        rx, ry = float(_np.interp(gg, GT, RX)), float(_np.interp(gg, GT, RY))
        return (xc + rx * k * math.sin(phi), yc + ry * k * math.cos(phi), z)
    return sheet(grid_points(fn, nu, nv), thick, outer=outer, inner=inner, rim=rim)


def lathe_sheet(profile, nu=24, thick=0.008, outer=1, inner=2, rim=2, flip=False):
    """A thick surface of revolution from an (r, z) profile traversed underside -> edge -> top (normals outward)."""
    def fn(u, v):
        j = int(round(v * (len(profile) - 1)))
        r, z = profile[j]
        a = TAU * u
        return (r * math.cos(a), r * math.sin(a), z)
    return sheet(grid_points(fn, nu, len(profile) - 1), thick, outer=outer, inner=inner, rim=rim, wrap_u=True, flip=flip)
