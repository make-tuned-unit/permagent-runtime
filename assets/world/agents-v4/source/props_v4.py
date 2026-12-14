"""Props for the first four agents (slice C2b): Henry's stylus, the Librarian's folio and quill, Strix's shield-tablet,
Polybot's checklist clipboard. Each rides the pivot the spec names (`Arm.R` for Henry's right hand, `Arm.L` for the
Librarian's folio and Strix's shield, `root` for the clipboard). Working lights are `_LIGHT = 2` vertices.

Hand anchors (Blender, rest pose): grip of Arm.L at (-0.36, -0.125, 0.53); Arm.R at (+0.36, -0.125, 0.53).
"""
import math

import numpy as np

from mathutils import Matrix, Vector

import geom_v4 as g
from geom_v4 import dl, sheet, grid_points

C0, C1, C2, EN, ME, DK, VE, AC = range(8)
LEATHER, VELLUM, GRAPH, GLASS = 8, 9, 10, 11


def basis(origin, up_hint, forward):
    """A frame whose +Y is `forward`, +Z is as close to `up_hint` as possible."""
    y = Vector(forward).normalized()
    z = (Vector(up_hint) - y * Vector(up_hint).dot(y)).normalized()
    x = y.cross(z)
    m = Matrix.Identity(4)
    for i in range(3):
        m[i][0], m[i][1], m[i][2] = x[i], y[i], z[i]
    m.translation = Vector(origin)
    return m


def place(bm, m):
    import bmesh
    bmesh.ops.transform(bm, matrix=m, verts=bm.verts)
    return bm


def stylus(W):
    """Henry's conductor stylus: 0.34 m, r 0.012, ivory with white-gold ferrules, tip lamp (working light)."""
    grip = Vector((0.36, -0.125, 0.53))
    d = Vector((0, -math.sin(math.radians(20)), -math.cos(math.radians(20))))
    a, b = grip - d * 0.12, grip + d * 0.22                    # 0.34 long, held a third of the way down
    body = dl.tube(a + d * 0.02, b - d * 0.02, 0.012, 10)
    W.add('Arm.R', 'detail', body, slot=C0)
    for p, ln in ((a, 0.02), (b - d * 0.035, 0.035)):
        W.add('Arm.R', 'detail', dl.tube(p, p + d * ln, 0.0135, 10), slot=ME)
    tip = dl.ellipsoid(b + d * 0.004, (0.010, 0.010, 0.010), 8, 5)
    g.set_light(tip, 2.0)
    W.add('Arm.R', 'detail', tip, slot=AC)


def folio(W, pivot='Arm.L', centre=(-0.36, -0.215, 0.64), face=(0.22, -0.78, 0.58), half=0.15, h=0.36, lines=8, cover=DK, page=VE, light_slot=AC):
    """The Librarian's open folio, 0.30 wide x 0.36 tall: two thick page blocks with ruled text, a leather cover, a ribbon."""
    centre, face = Vector(centre), Vector(face)
    m = basis(centre, (0, 0, 1), face)
    beta = math.radians(16)

    for sgn in (1, -1):
        def fn(u, v, sgn=sgn):
            r = half * u
            return (sgn * r * math.cos(beta), r * math.sin(beta), h * (0.5 - v))
        lf = sheet(grid_points(fn, 3, 5), 0.018, outer=page, inner=cover, rim=page, flip=(sgn < 0))
        place(lf, m)
        W.add(pivot, 'cast', lf)
        for k in range(lines):                                          # ruled text lines on each page
            z = h * 0.40 - k * (h * 0.80 / max(lines - 1, 1))
            ln = dl.rbox((sgn * half * 0.52 * math.cos(beta), half * 0.52 * math.sin(beta) + 0.0105, z),
                         (half * 0.74, 0.0016, 0.0035), 0.0, 1, rot=(0, 0, sgn * beta))
            place(ln, m)
            W.add(pivot, 'detail', ln, slot=DK)
    cover = sheet(grid_points(lambda u, v: ((u - 0.5) * 0.03, -0.007, h * (0.5 - v)), 1, 2), 0.012, outer=cover, inner=cover, rim=cover)
    place(cover, m)
    W.add(pivot, 'cast', cover)
    for zs in (-1, 1):                                              # bronze corner caps on the spine
        c = dl.rbox((0, -0.003, zs * (h / 2 - 0.014)), (0.034, 0.018, 0.028), 0.004, 1)
        place(c, m)
        W.add(pivot, 'detail', c, slot=ME)
    ribbon = dl.rbox((0.0, 0.0125, -0.01), (0.008, 0.003, h + 0.07), 0.0, 1)       # the bookmark ribbon, down the spread
    g.set_light(ribbon, 2.0)
    place(ribbon, m)
    W.add(pivot, 'detail', ribbon, slot=light_slot)


def quill(W):
    """A brass quill tucked into the stiff collar on the agent's right (-x)."""
    a, b = Vector((-0.215, 0.075, 1.255)), Vector((-0.262, 0.045, 1.575))
    W.add('root', 'detail', dl.tube(a, b, 0.0055, 6), slot=ME)
    d = (b - a).normalized()
    side = Vector((0.0, 1.0, 0.0)).cross(d).normalized() if False else Vector((1, 0, 0))

    def fn(u, v):
        t = 0.45 + 0.55 * v
        w = 0.03 * math.sin(math.pi * (0.1 + 0.9 * (1 - v) ** 0.8)) * (2 * u - 1)
        return tuple(a + d * ((b - a).length * t) + side * w + Vector((0, 0.004, 0)))
    W.add('root', 'detail', sheet(grid_points(fn, 2, 5), 0.003, outer=VE, inner=VE, rim=VE), slot=VE)


def shield(W):
    """Strix's heater shield on the Arm.L forearm: enamel field, steel border and owl-eye emblem, light line down the point."""
    cx, cy, ztop, H, HW = -0.36, -0.158, 0.875, 0.35, 0.108

    def hw(v):
        return HW * (1 - (max(v - 0.34, 0.0) / 0.66) ** 1.8) ** 0.6

    def fn(u, v):
        w = hw(v)
        x = (u * 2 - 1) * w
        dome = 0.013 * (1 - (x / HW) ** 2) * (1 - 0.5 * v)
        return (cx + x, cy - dome, ztop - H * v)
    G = grid_points(fn, 6, 10)
    W.add('Arm.L', 'cast', sheet(G, 0.014, outer=EN, inner=ME, rim=ME, flip=True))
    out = []
    for v in np.linspace(0, 1, 13):
        out.append((cx + hw(v), cy - 0.0075, ztop - H * v))
    for v in np.linspace(1, 0, 13)[1:-1]:
        out.append((cx - hw(v), cy - 0.0075, ztop - H * v))
    W.add('Arm.L', 'cast', dl.path_tube(out, 0.0065, 5, closed=True), slot=ME)
    ec = (cx, cy - 0.0185, ztop - 0.105)
    W.add('Arm.L', 'cast', dl.torus(ec, 0.046, 0.0065, 22, 5, rot=(math.pi / 2, 0, 0)), slot=ME)       # the owl-eye ring
    W.add('Arm.L', 'detail', dl.ellipsoid((ec[0], ec[1] - 0.003, ec[2]), (0.019, 0.007, 0.019), 8, 5), slot=ME)
    W.add('Arm.L', 'detail', dl.rbox((ec[0], ec[1] + 0.001, ec[2] + 0.072), (0.07, 0.006, 0.012), 0.002, 1, rot=(0, 0.0, 0)), slot=ME)   # the brow bar
    line = dl.rbox((cx, cy - 0.0205, ztop - 0.24), (0.008, 0.004, 0.15), 0.0, 1)                       # the evidence / working-light line
    g.set_light(line, 2.0)
    W.add('Arm.L', 'detail', line, slot=DK)
    for zz in (0.60, 0.83):                                          # leather straps round the forearm
        W.add('Arm.L', 'cast', dl.rbox((cx, -0.075, zz), (0.142, 0.146, 0.018), 0.006, 1), slot=LEATHER)


def clipboard(W):
    """Polybot's checklist clipboard, 0.12 x 0.16, hung from the harness on the agent's right chest (-x)."""
    cx, cy, cz = -0.15, -0.172, 0.93
    W.add('root', 'cast', dl.rbox((cx, cy, cz), (0.12, 0.010, 0.16), 0.003, 1), slot=1)
    W.add('root', 'detail', dl.rbox((cx, cy - 0.0065, cz - 0.005), (0.104, 0.003, 0.136), 0.0, 1), slot=VELLUM)
    W.add('root', 'detail', dl.rbox((cx, cy - 0.008, cz + 0.083), (0.05, 0.012, 0.022), 0.003, 1), slot=ME)       # clip
    for i in range(4):                                               # the engraved row grid
        zz = cz + 0.05 - i * 0.034
        W.add('root', 'detail', dl.rbox((cx, cy - 0.0085, zz), (0.09, 0.0015, 0.0035), 0.0, 1), slot=DK)
    led = dl.rbox((cx + 0.044, cy - 0.0105, cz + 0.05 - 2 * 0.034), (0.010, 0.004, 0.010), 0.0, 1)      # current-row LED
    g.set_light(led, 2.0)
    W.add('root', 'detail', led, slot=AC)
