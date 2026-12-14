"""Chassis v4 "Kouros" (slice C2a): the one shared body every agent wears.

Built from the repo's `detail_lib` primitives with the legacy pivot positions of hero-robot (so the runtime's
pivot maths, the wardrobe offsets and S4's blueprint all still fit), but rebuilt, not decimated:

  * exactly 14 parts: (root: Ceramic, Trim, StateLight) (Head: Ceramic, Trim, Faceplate)
    (Arm.L/R, Leg.L/R: Ceramic, Trim). Additive pivots (Forearm, Shin, Foot, Hand, digits) are flattened into
    their parent pivot; only `Head`, `Arm.L`, `Arm.R`, `Leg.L`, `Leg.R` are children of `robot`.
  * Kouros changes (spec 2.7): 16-petal brass rosettes instead of headphone ear hubs, a mask-shaped faceplate with a
    6 mm brass bezel (the optic is a shader's job; there are no eye or mouth meshes), a state torc at the collar,
    a flush chest plate with three state lines, a cuirass crease and a waist zone band.
  * triangles: head <= 4000, torso (root) <= 3000, each arm <= 1500, each leg <= 1000, total <= 12000.

Blender space: +Z up, faces -Y. Pivot names and positions (Blender): Head (0,0,1.45), Arm.L (-.27,0,1.07),
Arm.R (+.27,0,1.07), Leg.L (-.125,0,.68), Leg.R (+.125,0,.68). NB: `Arm.L` is at -x, which is the character's
RIGHT hand as seen from the front (the spec's prose says +x is the agent's left; the pivot NAMES are the contract).
"""
import math

import bpy
import numpy as np
from mathutils import Vector

import geom_v4 as g
import palette_v4 as pal
from geom_v4 import dl

HEAD = (0.0, 0.0, 1.45)
SHOULDER = {'L': (-0.27, 0.0, 1.07), 'R': (0.27, 0.0, 1.07)}
HIP = {'L': (-0.125, 0.0, 0.68), 'R': (0.125, 0.0, 0.68)}
PIVOTS = ('Head', 'Arm.L', 'Arm.R', 'Leg.L', 'Leg.R')
FACE_CENTER_Z = 1.46            # faceplate centre; eye line = +0.03, voice line = -0.095 (glyph space)
FACE_W, FACE_H = 0.44, 0.30

# Mask outline: (z, half width). Widest at the eye line (z 1.49): 0.44 m; 0.36 m at the chin (z 1.38); 0.30 tall.
MASK = [(1.310, 0.000), (1.312, 0.050), (1.320, 0.090), (1.334, 0.125), (1.355, 0.160), (1.380, 0.180),
        (1.430, 0.205), (1.490, 0.220), (1.535, 0.213), (1.570, 0.188), (1.592, 0.145), (1.605, 0.090), (1.610, 0.0)]
_mz = np.array([m[0] for m in MASK])
_mh = np.array([m[1] for m in MASK])


def mask_hw(z):
    return float(np.interp(z, _mz, _mh))


def head_surface_y(x, z):
    """Front (-y) surface of the head shell at (x, z); None outside the ellipsoid."""
    t = 1 - (x / 0.312) ** 2 - ((z - 1.47) / 0.292) ** 2
    return -0.268 * math.sqrt(t) if t > 0 else None


def sx(side):
    return -1.0 if side == 'L' else 1.0


def materials(trim_base, trim_orm):
    ceramic = dl.pbr('Ceramic • warm ivory', (0.83, 0.79, 0.67), 0.28, 0.0, coat=0.34, coat_rough=0.22)
    face = dl.pbr('Faceplate • optic glass', pal.lin('#07141A'), 0.24, 0.0, coat=0.18, coat_rough=0.3)
    state = dl.pbr('StateLight • torc and lines', (0.55, 0.62, 0.70), 0.4, 0.0, emission=(0.55, 0.62, 0.70), emit=0.5)
    trim = pal.palette_material('Trim • graphite and brass', trim_base, trim_orm)
    trim.use_backface_culling = True

    class TrimPalette:
        material = trim
        uv = {k: pal.trim_uv(k) for k in pal.TRIM_NAMES}
    return ceramic, face, state, TrimPalette


def faceplate_bm():
    """Glass patch following the head shell, outlined by MASK, 10 mm proud with a slight dome. UV = glyph space."""
    import bmesh
    bm = bmesh.new()
    uvl = bm.loops.layers.uv.verify()
    z0, z1 = MASK[0][0], MASK[-1][0]
    rows, cols = 14, 14
    grid = []
    for r in range(rows + 1):
        z = z0 + (z1 - z0) * r / rows
        hw = max(mask_hw(z), 0.012)
        line = []
        for c in range(cols + 1):
            x = -hw + 2 * hw * c / cols
            ys = head_surface_y(x, z)
            dome = 0.007 * (1 - (x / 0.22) ** 2) * (1 - ((z - FACE_CENTER_Z) / 0.15) ** 2)
            line.append(bm.verts.new((x, ys - 0.005 - max(dome * 0.5, 0.0), z)))
        grid.append(line)
    for r in range(rows):
        for c in range(cols):
            f = bm.faces.new((grid[r][c], grid[r][c + 1], grid[r + 1][c + 1], grid[r + 1][c]))
            f.smooth = True
    bmesh_dist = 1e-6
    bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=bmesh_dist)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    for f in bm.faces:                     # outward normal must point to -y
        if f.normal.y > 0:
            f.normal_flip()
    for f in bm.faces:
        for lp in f.loops:
            x, z = lp.vert.co.x, lp.vert.co.z
            lp[uvl].uv = ((x + 0.22) / 0.44, (z - FACE_CENTER_Z + 0.16) / 0.32)
    return bm


def bezel_path(n=22, off=-0.004):
    pts = []
    z0, z1 = MASK[0][0], MASK[-1][0]
    zs = [z0 + (z1 - z0) * k / n for k in range(n + 1)]
    right = [(mask_hw(z) if 0 < k < n else 0.0, z) for k, z in enumerate(zs)]
    # right side bottom to top, then left side top to bottom (skipping the pole points to avoid duplicates)
    for hw, z in right:
        pts.append((hw, z))
    for hw, z in reversed(right[1:-1]):
        pts.append((-hw, z))
    out = []
    for x, z in pts:
        ys = head_surface_y(x, z)
        dome = 0.0
        out.append((x, ys - 0.005 - dome + off, z))
    return out


def rosette(side, scale=1.4):
    """16-petal patera, ~Ø 0.126 (scale 1.4), conformed to the head ellipsoid with 4 mm relief; returns (brass bm, graphite underlay bm)."""
    import bmesh
    bm = bmesh.new()
    prof = [(0.012, 0.002), (0.026, 0.0085), (0.040, 0.006), (0.0465, 0.0), (0.040, -0.006), (0.026, -0.0085), (0.012, -0.002)]
    h = 0.0045
    for k in range(16):
        a = 2 * math.pi * k / 16
        ca, sa = math.cos(a), math.sin(a)
        top = [bm.verts.new((r * ca - w * sa, r * sa + w * ca, h)) for (r, w) in prof]
        bot = [bm.verts.new((r * ca - w * sa, r * sa + w * ca, 0.0)) for (r, w) in prof]
        bm.faces.new(top[::-1])
        for i in range(len(prof)):
            j = (i + 1) % len(prof)
            bm.faces.new((bot[j], bot[i], top[i], top[j]))
    boss = dl.lathe([(0, 0.0), (0.014, 0.0), (0.012, 0.006), (0, 0.0085)], 12)
    under = dl.lathe([(0, -0.0015), (0.050, -0.0015), (0.050, 0.0005), (0, 0.0005)], 20)
    import geom_v4
    geom_v4.merge_into(bm, boss)
    boss.free()

    def conform(b):
        for v in b.verts:
            lx, ly, lz = v.co
            y, z = lx * scale, 1.48 + ly * scale
            t = max(1 - (y / 0.268) ** 2 - ((z - 1.47) / 0.292) ** 2, 0.0)
            v.co = (side * (0.312 * math.sqrt(t) + lz + 0.0006), y, z)
        if side < 0:
            bmesh.ops.reverse_faces(b, faces=b.faces)
    conform(bm)
    conform(under)
    return bm, under


def mask_surround():
    """Ceramic brow ridge, cheek planes and chin lip around the glass: the face sits IN the head."""
    import bmesh
    pts = bezel_path(n=22, off=0.0)
    ring = [(p[0], p[2]) for p in pts]
    N = len(ring)
    rows = []
    for i in range(N + 1):
        x, z = ring[i % N]
        xp, zp = ring[(i + 1) % N]
        xm, zm = ring[(i - 1) % N]
        tx, tz = xp - xm, zp - zm
        ln = math.hypot(tx, tz) or 1.0
        nx, nz = tz / ln, -tx / ln                          # outward in the (x, z) plane
        top = g.smoothstep(1.50, 1.60, z)
        w = 0.034 + 0.030 * top                             # wider brow ridge above
        raise_ = 0.016 + 0.016 * top                        # taller brow
        def at(dist, lift):
            xx, zz = x + nx * dist, z + nz * dist
            ys = head_surface_y(xx, zz)
            ys = ys if ys is not None else -0.1
            return (xx, ys - lift, zz)
        rows.append([at(-0.002, 0.003), at(w * 0.35, raise_), at(w * 0.75, raise_ * 0.55), at(w, -0.001)])
    G = [list(map(Vector, r)) for r in rows]
    G[-1] = G[0]
    return g.sheet(G, 0.007, outer=0, inner=0, rim=0, wrap_u=True, flip=True)


def build_chassis(trim_base, trim_orm):
    k = dl.Kit('robot', 1.0)
    ceramic, face, state, TP = materials(trim_base, trim_orm)
    k.palette = TP
    P = 'pal:'
    nm = lambda node, kind: f'{node}_{kind}'

    def C(node, bm):  k.add(node, ceramic, bm, obj=nm('robot' if node == 'robot' else node, 'Ceramic'))
    def T(node, cell, bm):  k.add(node, P + cell, bm, obj=nm(node, 'Trim'))
    def S(node, bm):  k.add(node, state, bm, obj=nm(node, 'StateLight'))

    # ----------------------------------------------------------------------------------- root (torso)
    C('robot', dl.ellipsoid((0, 0, 0.90), (0.24, 0.178, 0.296), 28, 16))
    C('robot', dl.lathe([(0.055, 1.168), (0.165, 1.176), (0.170, 1.190), (0.158, 1.200), (0.070, 1.204)], 28))   # gorget
    T('robot', 'brass', dl.tube((0, 0, 1.14), (0, 0, 1.25), 0.066, 14))                                         # neck
    S('robot', dl.torus((0, 0, 1.2075), 0.150, 0.0085, 40, 6))                                                  # state torc
    # chest plate with three state lines (flush, 0.11 x 0.08)
    T('robot', 'brass', dl.rbox((0, -0.172, 1.04), (0.11, 0.034, 0.08), 0.012, 1))
    T('robot', 'glass', dl.rbox((0, -0.1895, 1.04), (0.092, 0.006, 0.060), 0.004, 1))
    for i in range(3):
        S('robot', dl.rbox((-0.004 + 0.0, -0.1935, 1.058 - i * 0.018), (0.062 - i * 0.012, 0.004, 0.006), 0.0015, 1))
    # cuirass crease: a 3 mm pectoral arc and the waist zone band
    z = 1.075
    rx, ry = g.torso_radius(z, 0.0015)
    arc = [(rx * math.sin(p), -ry * math.cos(p), z - 0.014 * math.cos(p * 1.4) * 0) for p in np.linspace(-1.12, 1.12, 22)]
    T('robot', 'graphite', dl.path_tube(arc, 0.0030, 4, closed=False))
    z = 0.725
    rx, ry = g.torso_radius(z, 0.0015)
    band = [(rx * math.cos(a), ry * math.sin(a), z) for a in np.linspace(0, 2 * math.pi, 36, endpoint=False)]
    T('robot', 'brass', dl.path_tube(band, 0.0055, 4, closed=True))
    # waist, hip yoke, back plate
    T('robot', 'brass', dl.tube((0, 0, 0.60), (0, 0, 0.72), 0.078, 14))
    T('robot', 'graphite', dl.torus((0, 0, 0.658), 0.125, 0.013, 20, 4))
    T('robot', 'graphite', dl.rbox((0, 0, 0.655), (0.30, 0.13, 0.07), 0.03, 1))
    T('robot', 'steel', dl.rbox((0, -0.066, 0.655), (0.12, 0.012, 0.04), 0.006, 1))
    T('robot', 'steel', dl.rbox((0, 0.185, 1.03), (0.16, 0.014, 0.10), 0.006, 1))
    for zz in (0.90, 0.93, 0.96):
        T('robot', 'graphite', dl.rbox((0, 0.176, zz), (0.13, 0.016, 0.008), 0.003, 1))

    # ----------------------------------------------------------------------------------- head
    k.pivot('Head', 'robot', HEAD)
    C('Head', dl.ellipsoid((0, 0, 1.47), (0.312, 0.268, 0.292), 28, 16))
    C('Head', mask_surround())
    k.add('Head', face, faceplate_bm(), obj='Head_Faceplate')
    T('Head', 'brass', dl.path_tube(bezel_path(), 0.0045, 5, closed=True))
    # seams: coronal, sagittal arc, neck line (3 mm engraved channels read as graphite)
    kk = math.sqrt(1 - (0.11 / 0.268) ** 2)
    cor = [(0.3125 * kk * math.cos(a), 0.11, 1.47 + 0.2925 * kk * math.sin(a)) for a in np.linspace(0, 2 * math.pi, 40, endpoint=False)]
    T('Head', 'graphite', dl.path_tube(cor, 0.0032, 4, closed=True))
    sag = [(0.0, -0.2688 * math.cos(e), 1.47 + 0.2925 * math.sin(e)) for e in np.linspace(math.radians(35), math.radians(215), 28)]
    T('Head', 'graphite', dl.path_tube(sag, 0.0032, 4, closed=False))
    for s in (-1, 1):
        ros, under = rosette(s)
        T('Head', 'brass', ros)
        T('Head', 'graphite', under)

    # ----------------------------------------------------------------------------------- arms
    for side in ('L', 'R'):
        s = sx(side)
        A = f'Arm.{side}'
        k.pivot(A, 'robot', SHOULDER[side])
        T(A, 'graphite', dl.ellipsoid((s * 0.282, 0, 1.07), (0.088, 0.087, 0.09), 10, 6))
        C(A, dl.ellipsoid((s * 0.30, 0, 1.078), (0.112, 0.108, 0.103), 14, 8))                         # pauldron cap
        C(A, dl.rbox((s * 0.33, -0.01, 0.95), (0.125, 0.135, 0.235), 0.055, 2))                        # upper arm
        T(A, 'graphite', dl.tube((s * 0.33, -0.01, 0.862), (s * 0.35, -0.02, 0.80), 0.047, 10))
        E = (s * 0.35, -0.02, 0.82)
        T(A, 'brass', dl.torus(E, 0.05, 0.012, 14, 4, rot=(0, math.pi / 2, 0)))                        # elbow ring
        T(A, 'graphite', dl.ellipsoid(E, (0.052, 0.058, 0.058), 10, 6))
        C(A, dl.rbox((s * 0.36, -0.07, 0.715), (0.128, 0.132, 0.19), 0.05, 2))                         # forearm
        T(A, 'brass', dl.torus((s * 0.36, -0.088, 0.618), 0.044, 0.009, 14, 4))                         # wrist cuff
        T(A, 'graphite', dl.rbox((s * 0.36, -0.10, 0.583), (0.104, 0.062, 0.078), 0.022, 1))            # palm block
        C(A, dl.rbox((s * 0.36, -0.133, 0.594), (0.09, 0.022, 0.06), 0.01, 1))                         # dorsal plate
        for i in range(4):                                                                              # fused fingers
            fx = s * 0.36 - s * (1.5 - i) * 0.0235
            C(A, dl.rbox((fx, -0.106, 0.505), (0.0215, 0.0215, 0.086), 0.008, 1))
        C(A, dl.rbox((s * 0.31, -0.097, 0.545), (0.022, 0.022, 0.06), 0.008, 1, rot=(0, s * 0.6, 0)))   # thumb

    # ----------------------------------------------------------------------------------- legs
    for side in ('L', 'R'):
        s = sx(side)
        L = f'Leg.{side}'
        x = s * 0.125
        k.pivot(L, 'robot', HIP[side])
        T(L, 'graphite', dl.ellipsoid((x, 0, 0.64), (0.087, 0.085, 0.08), 10, 6))
        C(L, dl.rbox((x, 0, 0.49), (0.164, 0.164, 0.25), 0.062, 2))                                     # thigh
        T(L, 'graphite', dl.tube((x, 0, 0.37), (x, -0.009, 0.335), 0.06, 10))
        T(L, 'graphite', dl.ellipsoid((x, -0.009, 0.345), (0.07, 0.072, 0.062), 10, 6))                 # knee
        kc = dl.lathe([(0, 0), (0.05, 0), (0.056, 0.012), (0.044, 0.026), (0, 0.03)], 14)
        dl.transform(kc, (x, -0.06, 0.345), (math.pi / 2, 0, 0))
        T(L, 'brass', kc)
        C(L, dl.rbox((x, -0.005, 0.215), (0.15, 0.152, 0.215), 0.054, 2))                               # shin
        T(L, 'tread', dl.rbox((x, -0.051, 0.0175), (0.185, 0.284, 0.035), 0.014, 1))                    # sole
        T(L, 'brass', dl.rbox((x, 0.03, 0.062), (0.15, 0.10, 0.06), 0.022, 1))                          # heel
        C(L, dl.superquadric((x, -0.072, 0.072), (0.088, 0.128, 0.058), 0.45, 0.55, 14, 8))              # shoe
        C(L, dl.superquadric((x, -0.02, 0.105), (0.072, 0.06, 0.045), 0.6, 0.7, 10, 6))                  # instep
    k.finish()
    bpy.context.view_layer.update()
    return k


def chassis_stats(k):
    """Triangles per part and per pivot from the built Kit objects."""
    parts = {}
    for o in k.objects:
        if o.type == 'MESH':
            parts[o.name] = g.tri_count(o)
    by_pivot = {}
    for name, n in parts.items():
        pv = name.split('_')[0]
        by_pivot[pv] = by_pivot.get(pv, 0) + n
    return parts, by_pivot


# Budgets (spec 2.7).
BUDGET = {'Head': 4000, 'robot': 3000, 'Arm.L': 1500, 'Arm.R': 1500, 'Leg.L': 1000, 'Leg.R': 1000}
BUDGET_TOTAL = 12000
