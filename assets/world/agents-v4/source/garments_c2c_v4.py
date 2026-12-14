"""Slice C2c: the other eight wardrobes (Reader, Watcher, Steward, Financier, Forecaster, Council, Picker, Grower).

Same rules as garments_v4: rest space at proportions 1, closed two-sided cloth (outer, lining, rim), palette slots,
`_LIGHT` 1 (state seam) and 2 (working light), no modifiers. Extra bones: `reader.Loupe` and `council.Diptych` are authored at
their rest angle and named `<id>.<Bone>.cast|detail` (the hinge sits at the bone origin the runtime will use).
"""
import math

import bmesh
import numpy as np
from mathutils import Vector

import geom_v4 as g
import props_v4 as props
from geom_v4 import dl, sheet, grid_points, smoothstep, lerp, head_radius, torso_radius
from garments_v4 import (C0, C1, C2, EN, ME, DK, VE, AC, LEATHER, VELLUM, GRAPH, GLASS, rad, ear_inlay, collar_arc,
                         torso_front_y, feather)


def torso_tab(zs, off):
    return ([torso_radius(z, off)[0] for z in zs], [torso_radius(z, off)[1] for z in zs])


def ring_garment(zs, off, phi0, phi1, nu, zh=None, thick=0.012, outer=C1, inner=C2, rim=AC, extra=0.0):
    """A garment hugging the torso from zs[0] down to zs[-1] (hem) over phi0..phi1 (from the back)."""
    RX, RY = torso_tab(zs, off)
    GT = [(zs[0] - z) / (zs[0] - zs[-1]) for z in zs]
    zh = zh or (lambda p: zs[-1])
    return g.drape(phi0, phi1, nu, GT, GT, RX, RY, zs[0], zh, thick, outer, inner, rim)


def pivot_pair(s):
    return 'Arm.L' if s < 0 else 'Arm.R'


# =================================================================================================== READER
def build_reader(W):
    ear_inlay(W)
    zs = [1.16, 1.076, 0.95, 0.824, 0.74]
    RX, RY = torso_tab(zs, 0.02)
    GT = [0, .2, .5, .8, 1.0]
    nu, nv = 36, 4
    gsx = [0, .1, .2, .35, .5, .65, .8, .9, 1.0]
    G = g.drape(rad(-168), rad(168), nu, [0, .22, .5, .78, .93, 1.0], GT, RX, RY, 1.16, lambda p: 0.74, 0.012,
                outer=lambda i, j: (AC if j >= 4 else C1), inner=C2, rim=AC)
    W.add('root', 'cast', G)
    for sgn in (-1, 1):                                              # collar points, enamel-edged
        W.add('root', 'cast', sheet(grid_points(lambda u, v, sgn=sgn: (sgn * (0.06 + 0.11 * u), -0.11 - 0.05 * u + 0.0 * v, 1.17 + 0.10 * (1 - u) * (1 - v) - 0.03 * v), 3, 2),
                                    0.009, outer=C1, inner=C2, rim=AC, flip=(sgn > 0)))
    for k in range(6):                                               # six brass buttons
        z = 1.07 - k * 0.058
        W.add('root', 'detail', dl.ellipsoid((0.0, torso_front_y(0, z, 0.026), z), (0.0095, 0.006, 0.0095), 6, 4), slot=ME)
    seam = dl.path_tube([(x, torso_front_y(x, 0.752, 0.026), 0.752) for x in np.linspace(-0.17, 0.17, 9)], 0.0032, 3, closed=False)
    g.set_light(seam, 1.0)
    W.add('root', 'detail', seam, slot=AC)
    # the flip-up loupe on its hinge (bone reader.Loupe, rest angle: standing above the right brow)
    hx, hy, hz = -0.20, -0.20, 1.63
    W.add('Loupe', 'cast', dl.tube((hx - 0.03, hy, hz), (hx + 0.03, hy, hz), 0.011, 8), slot=ME)
    W.add('Loupe', 'cast', dl.tube((hx, hy, hz), (hx, hy + 0.03, 1.665), 0.008, 6), slot=ME)
    ctr = (hx, hy + 0.045, 1.80)
    W.add('Loupe', 'cast', dl.torus(ctr, 0.13, 0.016, 26, 6, rot=(math.pi / 2, 0, 0)), slot=ME)
    rim = dl.torus((ctr[0], ctr[1] - 0.004, ctr[2]), 0.116, 0.0042, 24, 3, rot=(math.pi / 2, 0, 0))
    g.set_light(rim, 2.0)
    W.add('Loupe', 'detail', rim, slot=AC)
    W.add('Loupe', 'detail', dl.rbox((hx, hy + 0.02, 1.665), (0.05, 0.012, 0.022), 0.003, 1), slot=ME)
    # the open reading folio at the waist (left hand), pale vellum with a teal cover
    props.folio(W, 'Arm.L', centre=(-0.33, -0.20, 0.60), face=(0.20, -0.80, 0.56), half=0.16, h=0.22, lines=5, cover=C2, page=VE, light_slot=AC)


# =================================================================================================== WATCHER
def build_watcher(W):
    ear_inlay(W)
    # the peaked hood: a cowl over the back and top of the head, its brim 0.09 proud of the faceplate
    H = rad(142)
    zs = [1.80, 1.74, 1.66, 1.56, 1.46, 1.36, 1.28]
    gs = [0, .12, .28, .46, .66, .84, 1.0]

    def fn(u, v):
        phi = -H + 2 * H * u
        j = int(round(v * (len(zs) - 1)))
        zt, zb = 1.86, lerp(1.27, 1.665, smoothstep(rad(60), H, abs(phi)))
        z = zt - (zt - zb) * gs[j]
        rx, ry = head_radius(z, 0.042)
        rx, ry = max(rx, 0.02), max(ry, 0.02)
        brim = 0.09 * smoothstep(rad(100), H, abs(phi)) * smoothstep(0.35, 1.0, gs[j])
        k = (1 + brim * 3.0)
        return (rx * math.sin(phi) * k, ry * math.cos(phi) - brim * 0.0 - (brim * 1.0 if abs(phi) > rad(100) else 0.0), z)
    W.add('Head', 'cast', sheet(grid_points(fn, 28, len(zs) - 1), 0.016, outer=C1, inner=C2, rim={'u0': AC, 'u1': AC, 'v0': C2, 'v1': AC}))
    # the mast and its five-tick finial
    a, b = Vector((0.355, 0.085, 1.22)), Vector((0.30, 0.085, 2.27))
    W.add('root', 'cast', dl.tube(a, b, 0.0125, 8), slot=ME)
    fin = dl.ellipsoid(tuple(b + Vector((0, 0, 0.03))), (0.026, 0.026, 0.026), 10, 6)
    g.set_light(fin, 2.0)
    W.add('root', 'cast', fin, slot=AC)
    for k in range(5):
        ang = k * 2 * math.pi / 5
        W.add('root', 'detail', dl.rbox((b.x + 0.03 * math.cos(ang), b.y + 0.03 * math.sin(ang), b.z + 0.03), (0.006, 0.006, 0.02), 0.0, 1, rot=(0, 0, ang)), slot=ME)
    W.add('root', 'detail', dl.rbox((0.355, 0.085, 1.30), (0.034, 0.034, 0.03), 0.004, 1), slot=ME)             # clamp
    # the single-shoulder field cape (agent's right, -x): hem 0.45 at the back, 0.85 at the front edge
    GT = [0, .05, .12, .25, .45, .7, 1.0]
    RX = [.12, .30, .43, .47, .49, .50, .50]
    RY = [.10, .17, .20, .23, .27, .31, .34]
    zh = lambda p: 0.45 + 0.40 * smoothstep(rad(10), rad(-160), p)
    cape = g.drape(rad(-165), rad(25), 30, [0, .05, .12, .25, .45, .7, 0.9, 1.0], [0, .05, .12, .25, .45, .7, .9, 1.0], RX + [.50], RY + [.34], 1.23, zh,
                   0.012, outer=lambda i, j: (AC if j >= 6 else C1), inner=lambda i, j: C2, rim={'u0': AC, 'u1': C2, 'v0': C2, 'v1': AC},
                   pleat=lambda p, gg: 0.06 * smoothstep(0.1, 0.6, gg) * math.sin(7 * p + 2 * gg))
    W.add('root', 'cast', cape)
    seam = dl.path_tube([(-0.5 * math.sin(rad(-160)) * 0 - 0.28 * (1 + k * 0.14), -0.12 - 0.02 * k, 1.12 - 0.07 * k) for k in range(7)], 0.0033, 3, closed=False)
    g.set_light(seam, 1.0)
    W.add('root', 'detail', seam, slot=AC)
    W.add('root', 'detail', dl.ellipsoid((-0.255, -0.10, 1.17), (0.016, 0.01, 0.016), 6, 4), slot=ME)          # clasp
    # scanner case at the right hip and the hand scanner (right hand)
    W.add('root', 'cast', dl.rbox((-0.30, 0.06, 0.62), (0.16, 0.13, 0.11), 0.014, 1), slot=C2)
    W.add('root', 'detail', dl.rbox((-0.30, -0.0075, 0.62), (0.165, 0.012, 0.03), 0.002, 1), slot=AC)
    sc_a, sc_b = Vector((0.36, -0.10, 0.58)), Vector((0.36, -0.30, 0.50))
    W.add('Arm.R', 'cast', dl.tube(sc_a, sc_b, 0.022, 10), slot=ME)
    W.add('Arm.R', 'detail', dl.tube(sc_b, sc_b + (sc_b - sc_a).normalized() * 0.03, 0.026, 10), slot=AC)


# =================================================================================================== STEWARD
def build_steward(W):
    ear_inlay(W)
    # the apron: 0.30 wide at the chest widening to 0.56 at the knee hem (y 0.48), dark leather over a canvas lining
    zl = [1.12, 1.04, 0.95, 0.86, 0.78, 0.70, 0.62, 0.54, 0.48]

    def apron(u, v):
        z = zl[int(round(v * (len(zl) - 1)))]
        w = 0.30 + 0.26 * smoothstep(1.10, 0.48, z)
        x = (u - 0.5) * w
        zz = max(z, 0.78)
        rx, ry = torso_radius(zz)
        y0 = ry * math.sqrt(max(1 - (x / max(rx, 1e-3)) ** 2, 0.0)) + 0.016
        fl = 0.07 * smoothstep(0.78, 0.48, z)
        return (x, -(y0 + fl), z)
    W.add('root', 'cast', sheet(grid_points(apron, 6, len(zl) - 1), 0.020, outer=lambda i, j: (AC if j >= len(zl) - 2 else C1), inner=C2, rim=AC, flip=True))
    for sgn in (-1, 1):                                              # bib straps over the shoulders
        pts = []
        x = sgn * 0.12
        rz, ry_ = 0.256 + 0.014, 0.154 + 0.014
        for ang in np.linspace(rad(51), rad(140), 10):
            pts.append((x * 1.0, -ry_ * math.cos(ang), 0.9 + rz * math.sin(ang)))
        W.add('root', 'cast', dl.path_tube(pts, 0.013, 4, closed=False), slot=LEATHER)
    # tool belt, pockets, rivets, the open-end wrench and the bib lamp
    W.add('root', 'cast', sheet(grid_points(lambda u, v: (0.185 * math.sin(2 * math.pi * u), -0.105 * math.cos(2 * math.pi * u), 0.69 - 0.05 * v), 20, 1),
                                0.014, outer=LEATHER, inner=LEATHER, rim=LEATHER, wrap_u=True, flip=True))
    W.add('root', 'cast', dl.rbox((0.0, -0.118, 0.665), (0.05, 0.016, 0.046), 0.004, 1), slot=ME)
    for x in (-0.10, 0.0, 0.10):
        y = -(torso_radius(0.80)[1] * math.sqrt(max(1 - (x / torso_radius(0.80)[0]) ** 2, 0)) + 0.05)
        W.add('root', 'cast', dl.rbox((x, y - 0.004, 0.80), (0.072, 0.016, 0.07), 0.004, 1), slot=C2)
        for dx in (-0.026, 0.026):
            W.add('root', 'detail', dl.ellipsoid((x + dx, y - 0.014, 0.828), (0.0075, 0.005, 0.0075), 5, 3), slot=AC)
    wa, wb = Vector((-0.17, -0.10, 0.66)), Vector((-0.28, -0.16, 0.40))
    W.add('root', 'cast', dl.tube(wa, wb, 0.0095, 6), slot=ME)
    W.add('root', 'cast', dl.torus(tuple(wb + (wb - wa).normalized() * 0.02), 0.026, 0.0085, 14, 4, rot=(math.pi / 2, 0.4, 0)), slot=ME)
    lamp = dl.ellipsoid((0.0, -0.205, 1.05), (0.022, 0.012, 0.022), 8, 5)
    g.set_light(lamp, 2.0)
    W.add('root', 'detail', dl.lathe([(0, 0), (0.027, 0), (0.027, 0.008), (0, 0.012)], 12, center=(0.0, -0.187, 1.05), rot=(math.pi / 2, 0, 0)), slot=ME)
    W.add('root', 'detail', lamp, slot=AC)
    hem = dl.path_tube([(x, -(torso_radius(0.78)[1] * math.sqrt(max(1 - (x / torso_radius(0.78)[0]) ** 2, 0)) + 0.016 + 0.07 + 0.012), 0.488) for x in np.linspace(-0.27, 0.27, 9)], 0.003, 3, closed=False)
    g.set_light(hem, 1.0)
    W.add('root', 'detail', hem, slot=AC)
    # flat cap r 0.23 with a 0.10 front brim; rolled sleeve cuffs on both upper arms
    cap = g.lathe_sheet([(0.205, 1.700), (0.232, 1.704), (0.236, 1.742), (0.232, 1.776), (0.205, 1.786), (0.10, 1.790), (0.0, 1.790)], 28,
                        0.010, outer=lambda i, j: (AC if j == 1 else C1), inner=C2, rim=C2)
    W.add('Head', 'cast', cap)
    W.add('Head', 'cast', dl.torus((0, 0, 1.722), 0.235, 0.008, 28, 4), slot=AC)
    W.add('Head', 'cast', dl.rbox((0, -0.285, 1.728), (0.30, 0.11, 0.016), 0.006, 1, rot=(-0.12, 0, 0)), slot=C2)
    for s in (-1, 1):
        W.add(pivot_pair(s), 'cast', dl.torus((s * 0.33, -0.01, 0.985), 0.074, 0.019, 18, 5, rot=(0, 0.0, 0)), slot=C1)
        for k in range(3):
            W.add(pivot_pair(s), 'detail', dl.ellipsoid((s * 0.33 + 0.074 * math.cos(1 + k), -0.01 - 0.074 * math.sin(1 + k), 0.985), (0.0075, 0.0075, 0.0075), 5, 3), slot=AC)


# =================================================================================================== FINANCIER
def build_financier(W):
    ear_inlay(W)
    zs = [1.17, 1.08, 0.97, 0.86, 0.74]
    RX, RY = torso_tab(zs, 0.026)
    RX = [x + d for x, d in zip(RX, (0, 0, 0.02, 0.07, 0.13))]
    RY = [y + d for y, d in zip(RY, (0, 0, 0.0, 0.03, 0.06))]
    GT = [0, .21, .53, .79, 1.0]
    zh = lambda p: 0.74 - 0.14 * (1 - smoothstep(rad(10), rad(100), abs(p))) * 0 - 0.12 * smoothstep(rad(100), rad(40), abs(p)) * 0 - 0.16 * smoothstep(rad(150), rad(70), abs(p))
    coat = g.drape(rad(-152), rad(152), 40, [0, .22, .5, .78, .92, 1.0], [0, .22, .5, .78, .92, 1.0], RX + [RX[-1]], RY + [RY[-1]], 1.17, zh, 0.014,
                   outer=lambda i, j: (AC if j >= 4 else C1), inner=C2, rim={'u0': AC, 'u1': AC, 'v0': C2, 'v1': AC})
    W.add('root', 'cast', coat)
    # the waistcoat shows in the cut-away
    def wc(u, v):
        z = 1.12 - 0.40 * v
        x = (u - 0.5) * 0.25
        return (x, torso_front_y(x, z, 0.014), z)
    W.add('root', 'cast', sheet(grid_points(wc, 3, 6), 0.010, outer=C2, inner=C2, rim=C2, flip=True))
    # two swallowtails behind, 0.14 wide with a 0.06 gap, to y 0.38
    for s in (-1, 1):
        def tail(u, v, s=s):
            z = 0.76 - 0.38 * v
            x = s * (0.03 + 0.14 * u)
            ry = torso_radius(0.76)[1] * math.sqrt(max(1 - (x / torso_radius(0.76)[0]) ** 2, 0)) + 0.04
            return (x + s * 0.03 * v, ry + 0.045 * v, z)
        W.add('root', 'cast', sheet(grid_points(tail, 3, 5), 0.013, outer=C1, inner=C2, rim=AC))
    # wing collar, cravat, double-breasted buttons and the watch chain
    W.add('root', 'cast', collar_arc(1.18, 1.30, 120, 0.028, 0.03, 0.03, nu=10, nv=2, thick=0.010, slots=(VE, VE, ME)))
    W.add('root', 'cast', dl.ellipsoid((0, -0.115, 1.165), (0.035, 0.02, 0.028), 8, 5), slot=AC)
    for sx_ in (-0.05, 0.05):
        for z in (1.05, 0.95, 0.85):
            W.add('root', 'detail', dl.ellipsoid((sx_, torso_front_y(sx_, z, 0.032), z), (0.012, 0.007, 0.012), 6, 4), slot=ME)
    chain = [(x, torso_front_y(x, 0.88 + 0.03 * math.cos(x * 22), 0.03), 0.88 + 0.03 * math.cos(x * 22)) for x in np.linspace(-0.11, 0.05, 9)]
    W.add('root', 'detail', dl.path_tube(chain, 0.0035, 3, closed=False), slot=ME)
    seam = dl.path_tube([(0.0 + (0.016 if k % 2 else 0) * 0 - 0.095 + 0.0, torso_front_y(-0.095, 1.10 - k * 0.055, 0.03), 1.10 - k * 0.055) for k in range(7)], 0.003, 3, closed=False)
    g.set_light(seam, 1.0)
    W.add('root', 'detail', seam, slot=AC)
    # the ledger slab under the left arm and the pocket balance in the right hand
    W.add('Arm.L', 'cast', dl.rbox((-0.425, 0.0, 0.84), (0.075, 0.34, 0.50), 0.010, 1), slot=DK)
    W.add('Arm.L', 'cast', dl.rbox((-0.425, 0.172, 0.84), (0.079, 0.012, 0.504), 0.003, 1), slot=AC)
    W.add('Arm.L', 'cast', dl.rbox((-0.425, -0.0, 1.095), (0.079, 0.34, 0.012), 0.003, 1), slot=ME)          # the spine band
    W.add('Arm.L', 'detail', dl.rbox((-0.4635, -0.0, 0.84), (0.004, 0.30, 0.46), 0.0, 1), slot=VE)               # page edges
    stem_a, beam_c = Vector((0.36, -0.125, 0.53)), Vector((0.36, -0.20, 0.44))
    W.add('Arm.R', 'detail', dl.tube(stem_a, beam_c, 0.005, 5), slot=ME)
    W.add('Arm.R', 'cast', dl.rbox(tuple(beam_c), (0.22, 0.012, 0.012), 0.002, 1), slot=ME)
    jewel = dl.ellipsoid(tuple(beam_c + Vector((0, -0.008, 0))), (0.011, 0.008, 0.011), 6, 4)
    g.set_light(jewel, 2.0)
    W.add('Arm.R', 'detail', jewel, slot=AC)
    for s in (-1, 1):
        pc = beam_c + Vector((s * 0.105, 0, -0.07))
        for dx in (-0.025, 0.025):
            W.add('Arm.R', 'detail', dl.tube(beam_c + Vector((s * 0.105, 0, 0)), pc + Vector((dx, 0, 0.0)), 0.0022, 3), slot=ME)
        W.add('Arm.R', 'cast', dl.lathe([(0, 0), (0.048, 0.016), (0.042, 0.021), (0, 0.008)], 14, center=tuple(pc - Vector((0, 0, 0.004)))), slot=ME)


# =================================================================================================== FORECASTER
def build_forecaster(W):
    ear_inlay(W)
    # the astrolabe halo: two crossed brass rings (r 0.36 / 0.30, tube 0.014) behind the head on a slim mast
    cen = Vector((0.0, 0.32, 1.58))
    W.add('root', 'cast', dl.tube((0, 0.12, 1.16), tuple(cen - Vector((0, 0, 0.30))), 0.012, 8), slot=ME)
    for R, tilt in ((0.36, -0.26), (0.30, 0.46)):
        ring = dl.torus((0, 0, 0), R, 0.014, 36, 6, rot=(math.pi / 2, 0, 0))
        dl.transform(ring, tuple(cen), (tilt, 0, 0), pivot=(0, 0, 0))
        W.add('root', 'cast', ring, slot=ME)
        for k in range(24):                                         # degree notches every 15 degrees
            a = math.radians(15 * k)
            nb = dl.rbox((R * math.cos(a), 0.0, R * math.sin(a)), (0.006, 0.010, 0.026) if False else (0.012, 0.014, 0.014), 0.0, 1, rot=(0, -a, 0))
            dl.transform(nb, tuple(cen), (tilt, 0, 0), pivot=(0, 0, 0))
            W.add('root', 'detail', nb, slot=AC)
    # floor-length A-line robe, back hem radius 0.50, open at the front below the waist over an under-robe
    GT = [0, .16, .33, .50, .66, .82, 1.0]
    zr = [1.17, 1.08, 0.95, 0.80, 0.62, 0.45, 0.30]
    RX = [.17, .21, .25, .30, .36, .43, .50]
    RY = [.15, .19, .22, .27, .33, .40, .48]
    delta = lambda gg: rad(0.0) if gg < 0.5 else rad(44) * smoothstep(0.5, 1.0, gg)
    zh = lambda p: 0.08 + 0.25 * smoothstep(rad(70), rad(130), abs(p))
    PHI = rad(150)
    robe = g.drape(-PHI, PHI, 40, [0, .16, .33, .50, .66, .82, 1.0], GT, RX, RY, 1.17, zh, 0.012,
                   outer=lambda i, j: (AC if j >= 5 else C1), inner=C2, rim={'u0': AC, 'u1': AC, 'v0': C2, 'v1': AC}, flare=0.0,
                   pleat=lambda p, gg: 0.05 * smoothstep(0.2, 0.9, gg) * math.sin(9 * p + 1.5 * gg))
    W.add('root', 'cast', robe)
    # the under-robe panel seen through the opening
    def under(u, v):
        z = 0.86 - 0.52 * v
        x = (u - 0.5) * (0.18 + 0.12 * v)
        return (x, -(0.25 + 0.15 * v), z)
    W.add('root', 'cast', sheet(grid_points(under, 4, 6), 0.010, outer=C2, inner=C2, rim=AC, flip=True))
    # star-chart sash from the right shoulder (-x) to the left hip (+x), vellum star dots
    x0, z0, x1, z1 = -0.20, 1.13, 0.17, 0.74
    dxz = Vector((x1 - x0, z1 - z0)).normalized()
    perp = Vector((-dxz.y, dxz.x))

    def sash(u, v):
        cx, cz = lerp(x0, x1, v), lerp(z0, z1, v)
        w = (u - 0.5) * 0.08
        x, z = cx + perp.x * w, cz + perp.y * w
        return (x, torso_front_y(x, z, 0.012), z)
    W.add('root', 'cast', sheet(grid_points(sash, 3, 10), 0.009, outer=lambda i, j: (AC if i in (0, 2) else C2), inner=C2, rim=AC, flip=True))
    for k, t in enumerate(np.linspace(0.08, 0.92, 9)):
        cx, cz = lerp(x0, x1, t), lerp(z0, z1, t)
        W.add('root', 'detail', dl.ellipsoid((cx, torso_front_y(cx, cz, 0.0125), cz), (0.0075, 0.004, 0.0075), 5, 3), slot=VE)
    seam = dl.path_tube([(lerp(x0, x1, t) + perp.x * 0.041, torso_front_y(lerp(x0, x1, t) + perp.x * 0.041, lerp(z0, z1, t) + perp.y * 0.041, 0.015), lerp(z0, z1, t) + perp.y * 0.041) for t in np.linspace(0.05, 0.95, 9)], 0.0028, 3, closed=False)
    g.set_light(seam, 1.0)
    W.add('root', 'detail', seam, slot=AC)
    # the survey telescope (right hand, pointing down): brass, 0.42 long, objective ring is the working light
    a, b = Vector((0.36, -0.12, 0.60)), Vector((0.36, -0.19, 0.19))
    W.add('Arm.R', 'cast', dl.tube(a, b, 0.028, 10, r2=0.034), slot=ME)
    W.add('Arm.R', 'cast', dl.tube(a + (b - a) * 0.35, a + (b - a) * 0.40, 0.037, 10), slot=C1)
    obj = dl.torus(tuple(b), 0.034, 0.0055, 16, 4, rot=(0.17, 0, 0))
    g.set_light(obj, 2.0)
    W.add('Arm.R', 'detail', obj, slot=AC)


# =================================================================================================== COUNCIL
def build_council(W):
    ear_inlay(W)
    # the fan of three standing tablets above the head, fanned -22 / 0 / +22 degrees in the frontal plane
    for k, ang in enumerate((-30, 0, 30)):
        a = rad(ang)
        base = Vector((0.0, 0.0, 1.75))
        d = Vector((math.sin(a), 0, math.cos(a)))
        W.add('Head', 'cast', dl.tube(base, base + d * 0.12, 0.009, 6), slot=ME)
        c = base + d * (0.12 + 0.085) + Vector((0.035 * (k - 1), 0, 0))
        W.add('Head', 'cast', dl.rbox(tuple(c), (0.07, 0.015, 0.16), 0.004, 1, rot=(0, -a, 0)), slot=VE)
        W.add('Head', 'cast', dl.rbox(tuple(c - Vector((0, 0.0105, 0)), ), (0.076, 0.006, 0.166), 0.0, 1, rot=(0, -a, 0)), slot=AC)
        W.add('Head', 'detail', dl.rbox(tuple(c + Vector((0, -0.0165, 0)) * 1), (0.004, 0.003, 0.11), 0.0, 1, rot=(0, -a, 0)), slot=DK)   # engraved, not lit
    # the consular bridge: a curved yoke across the shoulders, bent 10 degrees down at the ends, two wings round the neck
    for sgn in (-1, 1):
        def wing(u, v, sgn=sgn):
            x = sgn * (0.16 + 0.215 * u)
            y = (v - 0.5) * 0.27
            z = 1.215 - 0.0 - max(abs(x) - 0.20, 0) * math.tan(rad(10))
            return (x, y, z + 0.012 * (1 - (2 * v - 1) ** 2))
        W.add('root', 'cast', sheet(grid_points(wing, 8, 4), 0.06, outer=AC, inner=C2, rim=ME, flip=(sgn > 0)))
    seam = dl.path_tube([(x, -0.133, 1.222 - max(abs(x) - 0.20, 0) * math.tan(rad(10))) for x in np.linspace(-0.37, 0.37, 11)], 0.0035, 3, closed=False)
    g.set_light(seam, 1.0)
    W.add('root', 'detail', seam, slot=ME)
    # warm-grey toga to y 0.32 at the front and 0.20 at the back with paired orchid stoles (clavi)
    zs = [1.15, 1.06, 0.95, 0.82, 0.66, 0.50, 0.32]
    RX = [.165, .20, .245, .27, .30, .325, .345]
    RY = [.14, .18, .205, .23, .25, .27, .29]
    GT = [(1.15 - z) / (1.15 - 0.32) for z in zs]
    zh = lambda p: 0.20 + 0.125 * smoothstep(rad(60), rad(110), abs(p))
    toga = g.drape(rad(-180), rad(180), 44, [0, .11, .24, .40, .60, .78, 1.0], [0] + GT[1:], RX, RY, 1.15, zh, 0.014,
                   outer=lambda i, j: (AC if j >= 5 else C1), inner=C2, rim=AC,
                   pleat=lambda p, gg: 0.03 * smoothstep(0.2, 0.9, gg) * math.sin(8 * p))
    W.add('root', 'cast', toga)
    for sx_ in (-0.095, 0.095):
        def stole(u, v, sx_=sx_):
            z = 1.14 - 0.82 * v
            x = sx_ + (u - 0.5) * 0.07
            rx = float(np.interp(z, zs[::-1], RX[::-1])); ry = float(np.interp(z, zs[::-1], RY[::-1]))
            return (x, -ry * math.sqrt(max(1 - (x / rx) ** 2, 0.0)) - 0.011, z)
        W.add('root', 'cast', sheet(grid_points(stole, 2, 8), 0.008, outer=lambda i, j: (EN if i == 1 else AC), inner=EN, rim=EN, flip=True))
    # the diptych (bone council.Diptych, closed at rest) in the left hand: two hinged tablets 0.14 x 0.20
    c = Vector((-0.36, -0.22, 0.60))
    for dz, sl in ((0.0, VE), (-0.014, AC)):
        W.add('Diptych', 'cast', dl.rbox(tuple(c + Vector((0, dz, 0))), (0.14, 0.012, 0.20), 0.003, 1), slot=sl)
    hinge = dl.tube(tuple(c + Vector((0.07, -0.007, -0.10))), tuple(c + Vector((0.07, -0.007, 0.10))), 0.0045, 5)
    g.set_light(hinge, 2.0)
    W.add('Diptych', 'detail', hinge, slot=ME)
    W.add('Diptych', 'detail', dl.rbox(tuple(c + Vector((0, 0.0, 0.0)) - Vector((0, 0.0065, 0))), (0.10, 0.003, 0.15), 0.0, 1), slot=ME)


# =================================================================================================== PICKER
def build_picker(W):
    ear_inlay(W)
    # the expedition brim: r 0.44, crown cylinder r 0.25 with an enamel band
    prof = [(0.200, 1.715), (0.31, 1.716), (0.40, 1.722), (0.44, 1.738), (0.445, 1.752), (0.40, 1.764), (0.31, 1.757), (0.26, 1.758),
            (0.252, 1.80), (0.252, 1.865), (0.235, 1.895), (0.12, 1.905), (0.0, 1.905)]
    hat = g.lathe_sheet(prof, 28, 0.010, outer=lambda i, j: (C2 if j < 7 else C1), inner=C2, rim=C2)
    W.add('Head', 'cast', hat)
    W.add('Head', 'cast', dl.torus((0, 0, 1.79), 0.256, 0.0125, 30, 4), slot=AC)
    W.add('Head', 'detail', dl.rbox((0.0, -0.268, 1.79), (0.05, 0.008, 0.035), 0.002, 1), slot=ME)
    # short capelet to y 0.95, open at the front
    GT = [0, .06, .14, .3, .55, .8, 1.0]
    RX = [.13, .30, .45, .48, .49, .49, .485]
    RY = [.11, .19, .22, .25, .27, .28, .285]
    zh = lambda p: 0.95 + 0.05 * (1 - smoothstep(rad(60), rad(150), abs(p)))
    cap = g.drape(rad(-150), rad(150), 28, [0, .06, .14, .3, .55, .8, .93, 1.0], [0, .06, .14, .3, .55, .8, .93, 1.0], RX + [.485], RY + [.285], 1.22, zh, 0.012,
                  outer=lambda i, j: (AC if j >= 6 else C1), inner=C2, rim={'u0': C2, 'u1': C2, 'v0': C2, 'v1': AC},
                  pleat=lambda p, gg: 0.05 * smoothstep(0.2, 0.8, gg) * math.sin(8 * p))
    W.add('root', 'cast', cap)
    ps = [(0.485 * 0.97 * math.sin(rad(a)), 0.285 * 0.97 * math.cos(rad(a)), 0.97) for a in np.linspace(-140, 140, 14)]
    sm = dl.path_tube(ps, 0.0033, 3, closed=False)
    g.set_light(sm, 1.0)
    W.add('root', 'detail', sm, slot=AC)
    # sample satchel (right hip, -x) with flap and buckle; three sample vials on a sash
    W.add('root', 'cast', dl.rbox((-0.31, 0.16, 0.60), (0.16, 0.25, 0.25), 0.02, 1), slot=LEATHER)
    W.add('root', 'cast', dl.rbox((-0.31, 0.16, 0.705), (0.168, 0.258, 0.07), 0.012, 1), slot=C2)
    W.add('root', 'detail', dl.rbox((-0.31, 0.037, 0.66), (0.03, 0.012, 0.04), 0.003, 1), slot=ME)
    x0, z0, x1, z1 = 0.19, 1.12, -0.18, 0.80
    dxz = Vector((x1 - x0, z1 - z0)).normalized()
    perp = Vector((-dxz.y, dxz.x))

    def sash(u, v):
        cx, cz = lerp(x0, x1, v), lerp(z0, z1, v)
        w = (u - 0.5) * 0.06
        x, z = cx + perp.x * w, cz + perp.y * w
        return (x, torso_front_y(x, z, 0.012), z)
    W.add('root', 'cast', sheet(grid_points(sash, 2, 8), 0.009, outer=LEATHER, inner=LEATHER, rim=LEATHER, flip=True))
    for t in (0.35, 0.55, 0.75):
        cx, cz = lerp(x0, x1, t), lerp(z0, z1, t)
        y = torso_front_y(cx, cz, 0.026)
        W.add('root', 'detail', dl.tube((cx, y, cz - 0.03), (cx, y, cz + 0.03), 0.0125, 6), slot=GLASS)
        W.add('root', 'detail', dl.tube((cx, y, cz + 0.03), (cx, y, cz + 0.045), 0.0135, 6), slot=ME)
    # the fan of three candidate cards (left hand), the top card edge is the working light
    cc = Vector((-0.355, -0.20, 0.64))
    for k, ang in enumerate((-12, 0, 12)):
        a = rad(ang)
        W.add('Arm.L', 'cast', dl.rbox(tuple(cc + Vector((0.03 * (k - 1) * 0, -0.012 * k, 0.0))), (0.16, 0.008, 0.22), 0.002, 1, rot=(0.0, a, 0)), slot=(VE if k < 2 else AC))
        if k == 2:
            edge = dl.rbox(tuple(cc + Vector((0.0, -0.026, 0.113))), (0.16, 0.006, 0.008), 0.0, 1, rot=(0.0, a, 0))
            g.set_light(edge, 2.0)
            W.add('Arm.L', 'detail', edge, slot=EN)


# =================================================================================================== GROWER
def build_grower(W):
    ear_inlay(W)
    # the sprouting pack: five curved stalks to y 1.75-2.05 with leaf blades, from a field pack
    W.add('root', 'cast', dl.rbox((0, 0.24, 0.93), (0.32, 0.12, 0.40), 0.03, 2), slot=LEATHER)
    W.add('root', 'cast', dl.rbox((0, 0.24, 1.10), (0.33, 0.125, 0.05), 0.012, 1), slot=C2)
    for xx in (-0.10, 0.10):
        W.add('root', 'cast', dl.rbox((xx, 0.0, 1.0), (0.04, 0.36, 0.014), 0.003, 1), slot=LEATHER)            # shoulder straps over the vest
    tops = [(-0.40, 0.36, 1.78), (-0.20, 0.31, 1.96), (0.0, 0.28, 2.08), (0.20, 0.31, 1.94), (0.40, 0.36, 1.74)]
    for k, (tx, ty, tz) in enumerate(tops):
        p0 = Vector((tx * 0.35, 0.25, 1.14))
        p2 = Vector((tx, ty, tz))
        p1 = Vector(((p0.x + p2.x) / 2 + tx * 0.15, 0.40, (p0.z + p2.z) / 2 - 0.02))
        pts = [tuple((1 - t) ** 2 * p0 + 2 * (1 - t) * t * p1 + t ** 2 * p2) for t in np.linspace(0, 1, 7)]
        W.add('root', 'cast', dl.path_tube(pts, 0.014, 4, closed=False), slot=C2)
        for j, t in enumerate((0.38, 0.55, 0.72, 0.88, 1.0)):
            pt = Vector(tuple((1 - t) ** 2 * p0 + 2 * (1 - t) * t * p1 + t ** 2 * p2))
            side = 1 if (j + k) % 2 == 0 else -1
            d = Vector((side * 0.55, 0.25, 0.80)).normalized() if t < 1 else Vector((0, 0.1, 1)).normalized()
            wid = Vector((0.0, 1.0, 0.0)) if t < 1 else Vector((1, 0, 0))
            W.add('root', 'cast', feather(pt, d, 0.15, wid, 0.052, 0.005, lambda v: EN, rows=3, n=5))
    bud = dl.ellipsoid((tops[2][0], tops[2][1], tops[2][2] + 0.065), (0.016, 0.016, 0.022), 6, 4)
    W.add('root', 'detail', bud, slot=AC)
    # the field vest to y 0.80 (canvas over field green)
    zs = [1.16, 1.076, 0.95, 0.80]
    RX, RY = torso_tab(zs, 0.022)
    G = g.drape(rad(-172), rad(172), 34, [0, .24, .6, .9, 1.0], [0, .24, .6, .9, 1.0], RX + [RX[-1]], RY + [RY[-1]], 1.16, lambda p: 0.80, 0.013,
                outer=lambda i, j: (AC if j >= 3 else C2), inner=C1, rim=AC)
    W.add('root', 'cast', G)
    seam = dl.path_tube([(x, torso_front_y(x, 0.812, 0.03), 0.812) for x in np.linspace(-0.16, 0.16, 9)], 0.0032, 3, closed=False)
    g.set_light(seam, 1.0)
    W.add('root', 'detail', seam, slot=AC)
    # the measurement staff: 1.85 m, notch ticks every 0.10 m, a sliding brass collar marker (the working light)
    sx, sy = 0.36, -0.125
    W.add('Arm.R', 'cast', dl.tube((sx, sy, 0.0), (sx, sy, 1.85), 0.016, 6), slot=LEATHER)
    for k in range(1, 19):
        W.add('Arm.R', 'detail', dl.rbox((sx, sy - 0.0165, 0.1 * k), (0.022 if k % 5 else 0.034, 0.004, 0.006), 0.0, 1), slot=VE)
    col = dl.tube((sx, sy, 1.02), (sx, sy, 1.06), 0.024, 10)
    g.set_light(col, 2.0)
    W.add('Arm.R', 'detail', col, slot=ME)
    W.add('Arm.R', 'cast', dl.ellipsoid((sx, sy, 1.865), (0.022, 0.022, 0.03), 8, 5), slot=ME)


BUILDERS = {'reader': build_reader, 'watcher': build_watcher, 'steward': build_steward, 'financier': build_financier,
            'forecaster': build_forecaster, 'council': build_council, 'picker': build_picker, 'growth_measurement': build_grower}
