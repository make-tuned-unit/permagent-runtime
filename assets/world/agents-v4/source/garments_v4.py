"""Garments and headwear for the first four agents (slice C2b): Henry, the Librarian, Strix, Polybot.

Everything is authored in agent rest space at proportions 1 (the runtime scales the whole agent), straight into a
`Wardrobe` that compiles to `<id>.<pivot>.cast|detail` meshes sharing one palette material. No modifiers and no cloth
simulation: the drapes are analytic surfaces (a meridian profile table plus seeded pleat functions), so the build
is deterministic and the triangle count is exact. Cloth is a closed two-sided sheet (outer and inner skin and a rim
strip), so a lining can be a different palette slot.

Palette slots: 0 ceramic accent, 1 cloth primary, 2 cloth secondary, 3 enamel, 4 metal, 5 leather/dark, 6 vellum,
7 agent accent; 8..11 shared neutrals (leather, vellum, graphite, glass).
"""
import math

import bmesh
import numpy as np
from mathutils import Vector

import geom_v4 as g
import props_v4 as props
from geom_v4 import dl, sheet, grid_points, smoothstep, lerp, head_radius, torso_radius

C0, C1, C2, EN, ME, DK, VE, AC = range(8)
LEATHER, VELLUM, GRAPH, GLASS = 8, 9, 10, 11
rad = math.radians


def torso_front_y(x, z, off):
    rx, ry = torso_radius(z)
    t = 1 - (x / rx) ** 2 if rx > 1e-6 else -1
    return -(ry * math.sqrt(max(t, 0.0)) + off)


def collar_arc(zlo, zhi, half_deg, off, flare, top_drop, nu=16, nv=4, thick=0.008, slots=(C1, C2, EN)):
    """A standing collar that follows the head ellipsoid (offset `off`, flaring `flare` m per m) over +-half_deg from the back."""
    H = rad(half_deg)

    def fn(u, v):
        phi = -H + 2 * H * u
        zt = zhi - top_drop * smoothstep(0.45 * H, H, abs(phi))
        z = zt - (zt - zlo) * v
        rx, ry = head_radius(z, 0.0)
        rx, ry = max(rx, 0.125), max(ry, 0.11)
        k = off + flare * (z - zlo)
        return ((rx + k) * math.sin(phi), (ry + k) * math.cos(phi), z)
    G = grid_points(fn, nu, nv)
    return sheet(G, thick, outer=slots[0], inner=slots[1], rim={'u0': slots[2], 'u1': slots[2], 'v0': slots[2], 'v1': slots[2]})


# =================================================================================================== HENRY
def ear_inlay(W, slot=AC):
    """An enamel ring set into each ear rosette, conformed to the head (the chassis rosette is shared brass)."""
    for side in (-1, 1):
        ring = dl.lathe([(0.039, 0.0), (0.052, 0.0), (0.052, 0.0016), (0.039, 0.0016)], 20)
        bm = ring
        for v in bm.verts:
            lx, ly, lz = v.co
            y, z = lx, 1.48 + ly
            t = max(1 - (y / 0.268) ** 2 - ((z - 1.47) / 0.292) ** 2, 0.0)
            v.co = (side * (0.312 * math.sqrt(t) + lz + 0.0050), y, z)
        if side < 0:
            bmesh.ops.reverse_faces(bm, faces=bm.faces)
        W.add('Head', 'detail', bm, slot=slot)


def build_henry(W):
    ear_inlay(W)
    # ---- primary: the long mantle with a train, open at the front over 100 degrees, pinned at the shoulders
    PHI = rad(130)
    nu = 48
    gs = [0, .03, .07, .12, .20, .35, .50, .65, .80, .90, .955, 1.0]
    nv = len(gs) - 1
    GT = [0, .03, .07, .12, .20, .35, .50, .65, .80, .90, 1.0]
    RX = [.10, .28, .42, .46, .485, .51, .52, .52, .50, .46, .42]
    RY = [.12, .20, .22, .22, .23, .27, .32, .38, .44, .49, .52]
    ZT = 1.235

    def zh(phi):
        return 0.05 + 0.25 * smoothstep(rad(75), rad(128), abs(phi))

    def fn(u, v):
        phi = -PHI + 2 * PHI * u
        gg = gs[int(round(v * nv))]
        z = ZT - (ZT - zh(phi)) * gg
        rx, ry = float(np.interp(gg, GT, RX)), float(np.interp(gg, GT, RY))
        flare = 1 + 0.10 * gg ** 3                                  # the hem flares
        amp = 0.17 * smoothstep(0.08, 0.55, gg) * (0.55 + 0.45 * gg)
        wph = 1 - smoothstep(rad(60), rad(128), abs(phi))
        ph = phi + 0.22 * math.sin(2.5 * gg)                        # folds drift as they fall
        pat = 2 * abs(math.sin(4.84 * ph + 0.4)) - 1                # 7 box pleats over the back, creased
        pat = 0.85 * pat + 0.15 * math.sin(11.0 * phi + 3 * gg)
        k = flare * (1 + amp * wph * pat)
        return (rx * k * math.sin(phi), ry * k * math.cos(phi), z)
    G = grid_points(fn, nu, nv)
    # outer: the tinted cream; the last quad row is the gold hem band; inner: the dark ink-teal lining
    mantle = sheet(G, 0.010, outer=lambda i, j: (ME if j >= nv - 1 else C1), inner=lambda i, j: (ME if j >= nv - 1 else C2),
                   rim={'u0': C2, 'u1': C2, 'v0': C2, 'v1': ME})
    W.add('root', 'cast', mantle)
    # state seam: an 8 mm channel 3 cm inside each front edge (light 1), 6 mm proud of the outer skin
    for c0, c1 in ((0, 1), (nu, nu - 1)):
        pts = []
        for j in range(1, nv):
            p = Vector(G[c0][j]).lerp(Vector(G[c1][j]), 0.6)
            n = Vector((p.x / 0.5, p.y / 0.4, 0)).normalized()
            pts.append(tuple(p + n * 0.0065))
        seam = dl.path_tube(pts, 0.0035, 4, closed=False)
        g.set_light(seam, 1.0)
        W.add('root', 'detail', seam, slot=EN)

    # white-gold piping: the hem all the way round, and the centre-back seam of the train

    # ---- secondary: Medici standing collar behind the head, ink-teal inside
    W.add('root', 'cast', collar_arc(1.20, 1.50, 75, 0.030, 0.12, 0.10, nu=12, nv=3, thick=0.009, slots=(C1, C2, ME)))

    # ---- secondary: the asymmetric sash, left shoulder to right hip, white-gold
    x0, z0, x1, z1 = 0.20, 1.13, -0.17, 0.72
    dxz = Vector((x1 - x0, z1 - z0)).normalized()
    perp = Vector((-dxz.y, dxz.x))

    def sash(u, v):
        t = v
        cx, cz = lerp(x0, x1, t), lerp(z0, z1, t) + 0.012 * math.sin(math.pi * t)
        w = (u - 0.5) * 0.09
        x, z = cx + perp.x * w, cz + perp.y * w
        return (x, torso_front_y(x, z, 0.0), z)
    W.add('root', 'cast', sheet(grid_points(sash, 3, 10), 0.010, outer=ME, inner=ME, rim=ME, flip=True, offset=0.0))
    # meander relief: small studs along the sash
    for t in np.linspace(0.08, 0.92, 9):
        cx, cz = lerp(x0, x1, t), lerp(z0, z1, t) + 0.012 * math.sin(math.pi * t)
        W.add('root', 'detail', dl.ellipsoid((cx, torso_front_y(cx, cz, 0.0105), cz), (0.009, 0.004, 0.009), 6, 4), slot=ME)

    # ---- the crown: a white-gold circlet r 0.19 / band 0.035 on the dome, tilted back 12 degrees, five laurel peaks
    tilt = math.tan(rad(12))

    def band(u, v):
        a = 2 * math.pi * u
        gx, gy = math.sin(a), -math.cos(a)               # unit direction, front = -y
        hc = 1.688 - 0.19 * tilt * gy                   # front (gy = -1) rides higher than the back
        z = hc + 0.026 - 0.052 * v
        rx, ry = head_radius(z, 0.0)
        bulge = 0.0065 * math.sin(math.pi * v)
        return ((rx + 0.005 + bulge) * gx, (ry + 0.005 + bulge) * gy, z)
    crown = sheet(grid_points(band, 32, 2), 0.007, outer=ME, inner=ME, rim=ME, wrap_u=True, flip=True)
    W.add('Head', 'cast', crown)
    for k, ang in enumerate((-50, -25, 0, 25, 50)):
        a = rad(ang)
        gx, gy = math.sin(a), -math.cos(a)
        hc = 1.688 - 0.19 * tilt * gy
        rx, ry = head_radius(hc + 0.026, 0.0)
        base = Vector(((rx + 0.006) * gx, (ry + 0.006) * gy, hc + 0.026 - 0.004))
        outward = Vector((gx, gy, 0)).normalized()
        d = (outward * 0.22 + Vector((0, 0, 1))).normalized()
        tang = Vector((math.cos(a), math.sin(a), 0)).normalized()
        h = 0.082 + 0.016 * (1 - abs(ang) / 50)

        def peak(u, v, base=base, d=d, tang=tang, h=h):
            w = 0.030 * math.sin(math.pi * (0.10 + 0.90 * (1 - v ** 0.8))) * (2 * u - 1) if v < 1 else 0
            p = base + d * (h * v) + tang * w
            return tuple(p)
        W.add('Head', 'cast', sheet(grid_points(peak, 2, 4), 0.006, outer=ME, inner=ME, rim=ME))
        gem = dl.ellipsoid(tuple(base + outward * 0.006 + Vector((0, 0, 0.0))), (0.014, 0.014, 0.0095), 8, 4)
        g.set_light(gem, 1.0)
        W.add('Head', 'detail', gem, slot=AC)

    # ---- tertiary: the fibula (three linked nodes, Henry's sigil) at the left shoulder
    fc = Vector((0.24, -0.108, 1.118))
    disc = dl.lathe([(0, 0.0), (0.045, 0.0), (0.045, 0.006), (0.036, 0.0095), (0, 0.0095)], 22)
    dl.transform(disc, tuple(fc), (-math.pi / 2, 0, 0))
    W.add('root', 'detail', disc, slot=ME)
    nodes = []
    for k in range(3):
        a = rad(90 + 120 * k)
        p = fc + Vector((0.021 * math.cos(a), -0.011, 0.021 * math.sin(a)))
        nodes.append(p)
        W.add('root', 'detail', dl.ellipsoid(tuple(p), (0.0085, 0.006, 0.0085), 6, 4), slot=ME)
    for k in range(3):
        W.add('root', 'detail', dl.tube(nodes[k], nodes[(k + 1) % 3], 0.0028, 4), slot=ME)

    props.stylus(W)


# =================================================================================================== LIBRARIAN
def build_librarian(W):
    ear_inlay(W)
    # ---- primary: the folio tower on the back (a stepped staircase of vellum spines on a bronze frame)
    FY = 0.395                                   # centre of the spines in depth (behind the head, clear of the dome)
    tops = [1.80, 1.90, 2.00, 2.05, 1.96, 1.87, 1.78]
    heights = [0.58, 0.55, 0.60, 0.62, 0.57, 0.58, 0.56]
    bases = [t - h for t, h in zip(tops, heights)]
    xs = [-0.15 + 0.05 * k for k in range(7)]
    W.add('root', 'cast', dl.rbox((0, 0.318, 1.29), (0.40, 0.020, 0.58), 0.006, 1), slot=ME)           # saddle plate behind the head, low
    for sx_ in (-0.19, 0.19):
        W.add('root', 'cast', dl.rbox((sx_, 0.385, 1.32), (0.024, 0.15, 0.64), 0.006, 1), slot=ME)     # rails, to just below the skyline
    for zz in (1.05, 1.30):                                                                              # struts to the back
        for sx_ in (-0.13, 0.13):
            W.add('root', 'cast', dl.rbox((sx_, 0.25, zz), (0.04, 0.14, 0.035), 0.006, 1), slot=ME)
    W.add('root', 'cast', dl.rbox((0, 0.395, 1.11), (0.37, 0.13, 0.20), 0.008, 1), slot=DK)               # the folio case at the foot
    W.add('root', 'cast', dl.rbox((0, FY, 1.60), (0.43, 0.135, 0.030), 0.006, 1), slot=LEATHER)            # the strap that binds the volumes
    W.add('root', 'detail', dl.rbox((0, FY + 0.071, 1.60), (0.05, 0.012, 0.044), 0.004, 1), slot=ME)       # its buckle
    W.add('root', 'detail', dl.rbox((0, 0.395 + 0.0655, 1.11), (0.20, 0.004, 0.06), 0.0, 1), slot=EN)  # its label
    for k in range(7):
        b, h, x = bases[k], heights[k], xs[k]
        W.add('root', 'cast', dl.rbox((x, 0.390, b - 0.006), (0.054, 0.13, 0.012), 0.0, 1), slot=ME)     # step bracket
        lean = {1: 0.16, 4: -0.13, 5: 0.07}.get(k, 0.0)                                                  # a few volumes lean
        W.add('root', 'cast', dl.rbox((x + math.sin(lean) * h / 2, FY, b + math.cos(lean) * h / 2), (0.046, 0.11, h), 0.005, 1, rot=(0, lean, 0)), slot=(VE, AC, C2, ME, AC, VE, C2)[k])   # spine, bound in book cloth
        for f in (0.18, 0.80):
            W.add('root', 'detail', dl.rbox((x, FY, b + h * f), (0.048, 0.113, 0.007), 0.0, 1), slot=ME)
        W.add('root', 'detail', dl.rbox((x, FY + 0.0585, b + h * 0.62), (0.034, 0.006, 0.020), 0.0, 1), slot=(EN if k % 2 == 0 else ME))
        W.add('root', 'detail', dl.rbox((x, FY + 0.0585, b + h * 0.42), (0.030, 0.004, 0.032), 0.0, 1), slot=DK)   # title label

    # ---- secondary: floor vestments, a straight column with a front split (0.32 to 0.62)
    nu, nv = 40, 10
    zf = [1.17, 1.12, 1.04, 0.95, 0.84, 0.72, 0.64, 0.58, 0.50, 0.40, 0.32]
    RX = [.175, .200, .235, .255, .260, .265, .270, .280, .290, .300, .300]
    RY = [.140, .160, .205, .215, .215, .230, .240, .250, .260, .280, .300]
    gj = [(1.17 - z) / (1.17 - 0.32) for z in zf]
    delta = [0.0 if z >= 0.64 else 0.20 * (0.64 - z) / 0.32 for z in zf]

    def zh(phi):
        return 0.10 + 0.22 * smoothstep(rad(170), rad(60), abs(math.atan2(math.sin(phi), math.cos(phi))))

    def fn(u, v):
        j = int(round(v * nv))
        d = delta[j]
        phi = d + u * (2 * math.pi - 2 * d)              # 0 = front
        z = 1.17 - (1.17 - zh(phi)) * gj[j]
        k = 1 + 0.007 * math.sin(14 * phi) * smoothstep(0.1, 0.5, gj[j])
        return (RX[j] * k * math.sin(phi), -RY[j] * k * math.cos(phi), z)
    G = grid_points(fn, nu, nv)
    robe = sheet(G, 0.010, outer=lambda i, j: (ME if j >= nv - 1 else C1), inner=C2, rim={'u0': AC, 'u1': AC, 'v0': C2, 'v1': ME}, flip=True)
    W.add('root', 'cast', robe)

    # ---- secondary: the high stiff collar, enamel-edged, wrapping the back of the head
    W.add('root', 'cast', collar_arc(1.19, 1.40, 108, 0.026, 0.05, 0.045, nu=18, nv=4, thick=0.010, slots=(C1, C2, ME)))

    # ---- secondary: the narrow vellum stole with enamel edge lines (ends above the split)
    nuS, nvS = 6, 10
    zs = np.linspace(1.165, 0.64, nvS + 1)

    def stole(u, v):
        z = float(zs[int(round(v * nvS))])
        taper = 1.0 - 0.55 * smoothstep(0.80, 1.0, v)
        x = (u - 0.5) * 0.09 * taper
        rx = float(np.interp(z, zf[::-1], RX[::-1]))
        ry = float(np.interp(z, zf[::-1], RY[::-1]))
        y = -ry * math.sqrt(max(1 - (x / rx) ** 2, 0.0)) - 0.007
        return (x, y, z)
    W.add('root', 'cast', sheet(grid_points(stole, nuS, nvS), 0.007, outer=lambda i, j: (AC if i in (0, nuS - 1) else VE),
                                inner=VE, rim=AC, flip=True))
    for sgn in (-1, 1):                                    # state seam along the stole edges
        pts = []
        for t in np.linspace(0, 0.82, 11):
            z = 1.165 - (1.165 - 0.64) * t
            x = sgn * 0.0405 * (1.0 - 0.55 * smoothstep(0.80, 1.0, t))
            rx = float(np.interp(z, zf[::-1], RX[::-1]))
            ry = float(np.interp(z, zf[::-1], RY[::-1]))
            pts.append((x, -ry * math.sqrt(max(1 - (x / rx) ** 2, 0.0)) - 0.0125, z))
        s = dl.path_tube(pts, 0.0028, 4, closed=False)
        g.set_light(s, 1.0)
        W.add('root', 'detail', s, slot=EN)

    props.quill(W)
    props.folio(W)


# =================================================================================================== STRIX
def feather(base, d, length, wid, a, b, slot_fn, rows=4, n=6, bend=(0, 0, 0)):
    d, wid = Vector(d).normalized(), Vector(wid).normalized()
    dep = d.cross(wid).normalized()
    prof = lambda v: max(math.sin(math.pi * min(v * 0.9 + 0.10, 1.0)), 0.0) ** 0.6
    return g.swept_blade(base, d, length, wid, dep, a_fn=lambda v: a * prof(v), b_fn=lambda v: b * prof(v),
                         bend=bend, rows=rows, n=n, slot_fn=slot_fn)


def build_strix(W):
    ear_inlay(W)
    tip = lambda lim: (lambda v: EN if v > lim else C1)
    # ---- primary: layered owl tufts: a fan of four tapered feathers on each side, swept back, oxblood tips
    for s in (-1, 1):
        for k, (out, back, L, a) in enumerate(((0.10, 0.34, 0.31, 0.030), (0.30, 0.28, 0.27, 0.030),
                                                (0.50, 0.22, 0.22, 0.028), (0.70, 0.16, 0.16, 0.026))):
            base = Vector((s * (0.095 + 0.016 * k), 0.025 + 0.004 * k, 1.735 - 0.006 * k))
            d = Vector((s * math.sin(out) * math.cos(back), math.sin(back), math.cos(out) * math.cos(back)))
            wid = Vector((math.cos(out) * s, 0, -math.sin(out)))
            W.add('Head', 'cast', feather(base, d, L, wid, a, 0.034, (lambda v: AC if v > 0.60 else (C1 if k % 2 == 0 else C2)),
                                          rows=5, n=6, bend=(0, 0.045, -0.01)))

    # ---- primary: overlapping feather-scale pauldrons in the identity enamel, steel-trimmed (3 tiers x 4 plates, fanned round the shoulder)
    for s in (-1, 1):
        pv = 'Arm.L' if s < 0 else 'Arm.R'
        for tier in range(3):
            for j, psi in enumerate((-72, -24, 24, 72)):
                ps = rad(psi)
                rad_dir = Vector((s * math.cos(ps), math.sin(ps), 0.0))
                ctr = Vector((s * 0.285, 0.0, 1.17 - 0.075 * tier))
                base = ctr + rad_dir * (0.085 + 0.012 * tier)
                d = (rad_dir * (0.62 + 0.10 * tier) + Vector((0, 0, -0.78))).normalized()
                tang = Vector((-rad_dir.y, rad_dir.x, 0.0))
                W.add(pv, 'cast', feather(base, d, 0.15 + 0.03 * tier, tang, 0.050, 0.011, lambda v: ME if v > 0.70 else AC, rows=3, n=5))

    # ---- primary: plumage on the back of the head and the upper back
    for zr, count in ((1.60, 8), (1.46, 8)):
        for k in range(count):
            ph = rad(-105 + 210 * (k + 0.5 * (zr < 1.5)) / count)
            rx, ry = head_radius(zr, 0.004)
            p = Vector((rx * math.sin(ph), ry * math.cos(ph), zr))
            n = Vector((math.sin(ph) / max(rx, 0.1), math.cos(ph) / max(ry, 0.1), 0.0)).normalized()
            d = (Vector((0, 0, -1)) * 0.93 + n * 0.28).normalized()
            wid = Vector((math.cos(ph), -math.sin(ph), 0))
            W.add('Head', 'cast', feather(p, d, 0.17, wid, 0.060, 0.010,
                                          (lambda v, zr=zr: AC if v > 0.80 else (C1 if zr != 1.48 else C2)), rows=3, n=5))
    for zr, count in ((1.155, 6), (1.085, 5)):
        for k in range(count):
            ph = rad(-62 + 124 * (k + 0.5 * (zr < 1.1)) / (count - 1))
            rx, ry = torso_radius(zr, 0.018)
            p = Vector((rx * math.sin(ph), ry * math.cos(ph), zr))
            n = Vector((math.sin(ph) / max(rx, 0.1), math.cos(ph) / max(ry, 0.1), 0.0)).normalized()
            d = (Vector((0, 0, -1)) * 0.93 + n * 0.30).normalized()
            wid = Vector((math.cos(ph), -math.sin(ph), 0))
            W.add('root', 'cast', feather(p, d, 0.15, wid, 0.044, 0.010, lambda v: AC if v > 0.78 else C2, rows=3, n=5))

    # ---- secondary: a short tabard, front and back panels (hem 0.56, flared clear of the gait)
    def panel(front, off):
        sgn = -1 if front else 1
        zlist = [0.97, 0.90, 0.82, 0.75, 0.68, 0.62, 0.56]

        def fn(u, v):
            z = zlist[int(round(v * (len(zlist) - 1)))]
            x = (u - 0.5) * (0.30 if z > 0.9 else 0.30 + 0.05 * (0.9 - z) / 0.34)
            zz = max(z, 0.78)
            rx, ry = torso_radius(zz)
            t = max(1 - (x / max(rx, 1e-3)) ** 2, 0.0)
            y0 = ry * math.sqrt(t) + off
            fl = 0.05 * smoothstep(0.78, 0.56, z)
            return (x, sgn * (y0 + fl), z)
        G = grid_points(fn, 6, len(zlist) - 1)
        return sheet(G, 0.012, outer=lambda i, j: (ME if j >= len(zlist) - 2 else AC), inner=C2, rim=ME, flip=front)
    W.add('root', 'cast', panel(True, 0.014))
    W.add('root', 'cast', panel(False, 0.032))
    ey = -(torso_radius(0.80)[1] * math.sqrt(1 - 0.0) + 0.014 + 0.02)
    W.add('root', 'cast', dl.torus((0.0, ey - 0.004, 0.805), 0.046, 0.0065, 20, 5, rot=(math.pi / 2, 0, 0)), slot=ME)       # the owl-eye emblem
    W.add('root', 'detail', dl.ellipsoid((0.0, ey - 0.008, 0.805), (0.017, 0.007, 0.017), 7, 4), slot=ME)
    W.add('root', 'detail', dl.rbox((0.0, ey - 0.004, 0.865), (0.075, 0.006, 0.011), 0.002, 1), slot=ME)                      # the brow bar
    for front, off in ((True, 0.014), (False, 0.032)):          # state seam on the hem
        sgn = -1 if front else 1
        pts = []
        for x in np.linspace(-0.15, 0.15, 9):
            rx, ry = torso_radius(0.78)
            y0 = ry * math.sqrt(max(1 - (x / rx) ** 2, 0.0)) + off
            pts.append((x * 1.17, sgn * (y0 + 0.062), 0.575))
        sm = dl.path_tube(pts, 0.0032, 4, closed=False)
        g.set_light(sm, 1.0)
        W.add('root', 'detail', sm, slot=EN)

    props.shield(W)


# =================================================================================================== POLYBOT
def rounded_rect_xz(cx, cz, w, h, r, y, n=4):
    pts = []
    for (px, pz, a0) in ((cx + w / 2 - r, cz + h / 2 - r, 0), (cx - w / 2 + r, cz + h / 2 - r, math.pi / 2),
                         (cx - w / 2 + r, cz - h / 2 + r, math.pi), (cx + w / 2 - r, cz - h / 2 + r, 1.5 * math.pi)):
        for i in range(n + 1):
            a = a0 + (math.pi / 2) * i / n
            pts.append((px + r * math.cos(a), y, pz + r * math.sin(a)))
    return pts


HOUSING_SLOT = C0


def build_polybot(W):
    # ---- primary: the square housing (rounded box 0.67 x 0.61 x 0.60, open underneath) with a 0.40 x 0.26 window
    outer = dl.rbox((0, 0, 1.49), (0.67, 0.61, 0.60), 0.03, 2)
    cavity = dl.rbox((0, 0, 1.45), (0.635, 0.58, 0.62), 0.012, 1)
    window = dl.rbox((0, -0.30, 1.46), (0.40, 0.09, 0.26), 0.02, 2)
    housing = g.boolean_diff(outer, [cavity, window])
    sl = housing.faces.layers.int.new('slot')
    for f in housing.faces:
        f[sl] = HOUSING_SLOT
    W.add('Head', 'cast', housing)
    # window frame rim and its state seam
    rim = dl.path_tube(rounded_rect_xz(0, 1.46, 0.404, 0.264, 0.02, -0.3045), 0.0055, 5, closed=True)
    W.add('Head', 'cast', rim, slot=ME)
    seam = dl.path_tube(rounded_rect_xz(0, 1.46, 0.372, 0.232, 0.018, -0.2995), 0.0033, 3, closed=True)
    g.set_light(seam, 1.0)
    W.add('Head', 'detail', seam, slot=EN)
    # housing seam rivets (graphite)
    for (x, y, z) in [(sx_ * 0.30, -0.3025, zz) for sx_ in (-1, 1) for zz in (1.215, 1.765)] + [(sx_ * 0.3345, yy, 1.73) for sx_ in (-1, 1) for yy in (-0.2, 0.2)]:
        W.add('Head', 'detail', dl.ellipsoid((x, y, z), (0.0085, 0.0085, 0.0085), 5, 3), slot=GRAPH)
    for yy in (-0.3055,):                                 # gunmetal bevel frame round the front and back faces
        W.add('Head', 'cast', dl.path_tube(rounded_rect_xz(0, 1.49, 0.664, 0.594, 0.028, yy), 0.0085, 4, closed=True), slot=ME)
    for zz in (1.255, 1.705):                                    # identity-trim bands across the front
        W.add('Head', 'cast', dl.rbox((0, -0.3068, zz), (0.50, 0.006, 0.024), 0.002, 1), slot=AC)
    for sx_ in (-1, 1):                                          # side bands and status pips
        W.add('Head', 'cast', dl.rbox((sx_ * 0.3368, 0.0, 1.60), (0.006, 0.46, 0.022), 0.002, 1), slot=AC)
        for k, sl in enumerate((AC, EN)):
            W.add('Head', 'detail', dl.ellipsoid((sx_ * 0.339, -0.23, 1.47 + k * 0.05), (0.008, 0.016, 0.016), 6, 4), slot=sl)
    W.add('Head', 'cast', dl.rbox((0, -0.335, 1.612), (0.47, 0.095, 0.024), 0.007, 2, rot=(0.22, 0, 0)), slot=ME)   # brow visor
    W.add('Head', 'detail', dl.rbox((0, -0.372, 1.598), (0.44, 0.012, 0.010), 0.002, 1, rot=(0.22, 0, 0)), slot=AC)
    # shoulder hardware: gunmetal plates with identity bands, in front view they widen the outline
    for sx_, pv in ((-1, 'Arm.L'), (1, 'Arm.R')):
        W.add(pv, 'cast', dl.rbox((sx_ * 0.345, 0.0, 1.158), (0.19, 0.21, 0.050), 0.014, 1), slot=ME)
        W.add(pv, 'cast', dl.rbox((sx_ * 0.345, 0.0, 1.127), (0.196, 0.216, 0.014), 0.004, 1), slot=AC)
        W.add(pv, 'cast', dl.rbox((sx_ * 0.405, 0.0, 1.27), (0.045, 0.06, 0.20), 0.008, 1), slot=ME)      # the shoulder pylon
        W.add(pv, 'detail', dl.rbox((sx_ * 0.405, 0.0, 1.382), (0.049, 0.064, 0.026), 0.004, 1), slot=AC)
    lip = dl.path_tube(dl.rounded_rect_path(0, 0, 1.2, 0.668, 0.608, 0.03, 4), 0.0075, 4, closed=True)
    W.add('Head', 'cast', lip, slot=ME)
    for sx_ in (-1, 1):                                          # side vents
        for k in range(2):
            W.add('Head', 'detail', dl.rbox((sx_ * 0.3345, 0.0, 1.30 + k * 0.05), (0.006, 0.20, 0.016), 0.003, 1), slot=GRAPH)
    # ---- primary: the dorsal radiator with seven proud fins
    W.add('root', 'cast', dl.rbox((0, 0.29, 0.925), (0.46, 0.22, 0.52), 0.02, 2), slot=C2)
    for k in range(7):
        x = (k - 3) * 0.062
        W.add('root', 'cast', dl.rbox((x, 0.455, 0.925), (0.012, 0.11, 0.46), 0.003, 1), slot=C2)
        W.add('root', 'cast', dl.rbox((x, 0.455, 1.159), (0.017, 0.114, 0.012), 0.003, 1), slot=ME)   # brass-style fin top

    # ---- secondary: utility harness, two vertical straps and a belt (gunmetal)
    for sx_ in (-0.15, 0.15):
        def strap(u, v, sx_=sx_):
            z = 1.165 - (1.165 - 0.76) * v
            x = sx_ + (u - 0.5) * 0.034
            return (x, torso_front_y(x, z, 0.006), z)
        W.add('root', 'cast', sheet(grid_points(strap, 2, 9), 0.008, outer=AC, inner=C1, rim=C1, flip=True))

    def belt(u, v):
        a = 2 * math.pi * u
        z = 0.775 - 0.05 * v
        rx, ry = torso_radius(max(z, 0.76), 0.012)
        return (rx * math.sin(a), -ry * math.cos(a), z)
    W.add('root', 'cast', sheet(grid_points(belt, 28, 2), 0.010, outer=C1, inner=C1, rim=C1, wrap_u=True, flip=True))
    W.add('root', 'cast', dl.rbox((0, -0.172, 0.75), (0.05, 0.014, 0.046), 0.004, 1), slot=ME)       # buckle
    W.add('root', 'detail', dl.rbox((0, -0.1805, 0.75), (0.026, 0.004, 0.02), 0.0, 1), slot=GRAPH)

    props.clipboard(W)


BUILDERS = {'henry': build_henry, 'librarian': build_librarian, 'strix': build_strix, 'polybot': build_polybot}
