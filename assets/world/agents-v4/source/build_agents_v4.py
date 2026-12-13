"""Entry point of the agents kit v4 (slices C2a + C2b): chassis "Kouros" + the first four wardrobes.

    Blender -b --factory-startup -P build_agents_v4.py -- [--agents henry,librarian,strix,polybot]
                                                          [--out DIR] [--no-export] [--blend]

Steps, in order: palette (agent-look.json is checked against the Appendix B fallback), chassis (14 parts, 6 pivots),
wardrobes, GLB export (`agents-v4-preview.glb`, uncompressed: the existing kit pipeline compresses in a separate step,
`compress-world-glb.mjs`), validation of the EXPORTED file, manifest (`agents-v4-preview.manifest.json`).

`build_scene(agents)` is reused by render_review_v4.py so the reviews always show exactly what is exported.
Run heavy invocations under the machine mutex (see the task notes): this script exports, so it does.
"""
import hashlib
import json
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import bpy                                   # noqa: E402

import chassis_v4                            # noqa: E402
import garments_v4                           # noqa: E402
import garments_c2c_v4                       # noqa: E402
garments_v4.BUILDERS.update(garments_c2c_v4.BUILDERS)
import geom_v4 as g                          # noqa: E402
import palette_v4 as pal                     # noqa: E402
from geom_v4 import dl                       # noqa: E402

KIT_DIR = HERE.parent
KIT_VERSION = 'agents-kit-v4-preview'
DEFAULT_AGENTS = ['henry', 'librarian', 'strix', 'polybot']
ALL_AGENTS = pal.ROSTER


def build_scene(agents=DEFAULT_AGENTS, reset=True):
    """Builds chassis + wardrobes into the current scene. Returns a dict with the pieces."""
    if reset:
        dl.reset_scene()
    look = pal.load_look()
    wb, wo, tb, to = pal.make_blender_images(look)
    kit = chassis_v4.build_chassis(tb, to)
    wmat = pal.palette_material('Wardrobe • palette', wb, wo, vertex_ao=True)
    wards, wobjs = {}, []
    for a in agents:
        root = bpy.data.objects.new(f'wardrobe.{a}', None)
        root.empty_display_type = 'PLAIN_AXES'
        bpy.context.scene.collection.objects.link(root)
        W = g.Wardrobe(a, pal, wmat)
        garments_v4.BUILDERS[a](W)
        objs = W.compile(root)
        wards[a] = dict(W=W, root=root, objs=objs)
        wobjs += [root] + objs
    bpy.context.view_layer.update()
    ao = bake_ao(kit, [o for d in wards.values() for o in d['objs']])
    return dict(look=look, kit=kit, wardrobes=wards, wobjs=wobjs, wmat=wmat, ao=ao)


def bake_ao(kit, wobjs, radius=0.05, nrays=12):
    """Contact AO into the wardrobe vertices (COLOR_0, float RGB, 1 = open, down to 0.45 under collars, plates and straps).
    Agents overlap in rest space, so each agent is occluded only by the chassis and its own wardrobe."""
    import math
    import random
    from mathutils import Vector
    from mathutils.bvhtree import BVHTree
    chassis = [x for x in kit.objects if x.type == 'MESH']
    by_agent = {}
    for o in wobjs:
        by_agent.setdefault(o.name.split('.')[0], []).append(o)
    rng = random.Random(7)
    local = []
    for _ in range(nrays):
        u, v = rng.random(), rng.random()
        r, ph = math.sqrt(u), 2 * math.pi * v
        local.append((r * math.cos(ph), r * math.sin(ph), math.sqrt(max(0.0, 1 - u))))
    stats = []
    for agent, objs in by_agent.items():
        verts, polys = [], []
        for o in chassis + objs:
            mw = o.matrix_world
            base = len(verts)
            verts += [mw @ v.co for v in o.data.vertices]
            polys += [tuple(base + i for i in p.vertices) for p in o.data.polygons]
        tree = BVHTree.FromPolygons(verts, polys)
        for o in objs:
            me = o.data
            mw = o.matrix_world
            m3 = mw.to_3x3()
            cols = []
            for v in me.vertices:
                p = mw @ v.co
                n = (m3 @ v.normal).normalized()
                t = n.cross(Vector((0, 0, 1)) if abs(n.z) < 0.9 else Vector((1, 0, 0))).normalized()
                bt = n.cross(t)
                occ = 0.0
                for (lx, ly, lz) in local:
                    d = t * lx + bt * ly + n * lz
                    hit = tree.ray_cast(p + n * 0.002, d, radius)
                    if hit[0] is not None and hit[3] > 0.004:
                        occ += (1.0 - hit[3] / radius) ** 2
                ao = max(0.45, 1.0 - 0.9 * occ / nrays)
                cols += [ao, ao, ao, 1.0]
                stats.append(ao)
            ca = me.color_attributes.new(name='Col', type='FLOAT_COLOR', domain='POINT')
            ca.data.foreach_set('color', cols)
    return {'vertices': len(stats), 'mean': round(sum(stats) / max(len(stats), 1), 3), 'min': round(min(stats), 3) if stats else None}


def export_glb(path, objs):
    bpy.ops.object.select_all(action='DESELECT')
    for o in objs:
        o.select_set(True)
    kw = dict(filepath=str(path), export_format='GLB', use_selection=True, export_apply=True, export_yup=True,
              export_extras=True, export_texcoords=True, export_normals=True, export_tangents=False,
              export_materials='EXPORT', export_animations=False, export_cameras=False, export_lights=False,
              export_image_format='AUTO', export_attributes=True, export_vertex_color='MATERIAL')
    bpy.ops.export_scene.gltf(**kw)


def sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()


def main(argv):
    opts = {'agents': DEFAULT_AGENTS, 'out': KIT_DIR, 'export': True, 'blend': False, 'color': 'base'}
    it = iter(argv)
    for a in it:
        if a == '--agents':
            opts['agents'] = next(it).split(',')
        elif a == '--out':
            opts['out'] = Path(next(it))
        elif a == '--all':
            opts['agents'] = pal.ROSTER
        elif a == '--color':
            opts['color'] = next(it)
        elif a == '--no-export':
            opts['export'] = False
        elif a == '--blend':
            opts['blend'] = True
    out = Path(opts['out'])
    pal.COLOR = opts['color']
    tag = '' if opts['color'] == 'base' else '-' + opts['color']
    t0 = time.time()
    S = build_scene(opts['agents'])
    parts, by_pivot = chassis_v4.chassis_stats(S['kit'])
    print(f'[build] chassis parts={len(parts)} tris={sum(parts.values())} {by_pivot}')
    for a, d in S['wardrobes'].items():
        print(f'[build] {a}: {d["W"].triangles()}')
    if not opts['export']:
        return
    glb = out / f'agents-v4-preview{tag}.glb'
    export_glb(glb, S['kit'].objects + S['wobjs'])
    print(f'[build] exported {glb} ({glb.stat().st_size} bytes) in {time.time() - t0:.1f}s')
    import validate_agents_v4 as val
    report = val.validate_glb(glb, S['look'], opts['agents'])
    (out / f'agents-v4-preview{tag}.validation.json').write_text(json.dumps(report, indent=1))
    manifest = {
        'version': KIT_VERSION,
        'file': glb.name,
        'bytes': glb.stat().st_size,
        'sha256': sha256(glb),
        'compression': 'none (uncompressed GLB; assemble_kit_v3b.py uses neither meshopt nor Draco, compress-world-glb.mjs is a separate step)',
        'blender': bpy.app.version_string,
        'lookSource': S['look']['source'],
        'lookVersion': S['look']['version'],
        'lookPath': S['look']['path'],
        'colorMode': opts['color'],
        'colorOverlay': 'agent-look-color-v2.json' if opts['color'] == 'v2' else None,
        'colorGuardrails': pal.check_guardrails(S['look']),
        'vertexAO': {**S['ao'], 'channel': 'COLOR_0 (float RGB) multiplied into the palette base colour; runtime material needs vertexColors: true'},
        'agents': opts['agents'],
        'chassis': {
            'parts': report['chassis']['parts'],
            'partCount': report['chassis']['partCount'],
            'trianglesTotal': report['chassis']['trianglesTotal'],
            'trianglesByPivot': report['chassis']['byPivot'],
            'pivots': report['chassis']['pivots'],
        },
        'wardrobes': report['agents'],
        'palette': {'wardrobe': '128x128 base + ORM, 8 cols x 16 rows, nearest', 'chassisTrim': '64x64 base + ORM, 4 x 4'},
        'notYetBuilt': ['henry.root.seated.cast (Henry seated mantle variant, C4 follow-up)', 'prop bones reader.Loupe / council.Diptych (C2c)'],
        'validation': {'ok': report['ok'], 'errors': report['errors'], 'warnings': report['warnings']},
    }
    (out / f'agents-v4-preview{tag}.manifest.json').write_text(json.dumps(manifest, indent=1))
    print(f'[build] manifest written; validation ok={report["ok"]} errors={len(report["errors"])} warnings={len(report["warnings"])}')
    if opts['blend']:
        bpy.ops.wm.save_as_mainfile(filepath=str(out / f'agents-v4-preview{tag}.blend'), compress=True)
    if not report['ok']:
        for e in report['errors']:
            print('[validate] ERROR', e)
        sys.exit(2)


if __name__ == '__main__':
    argv = sys.argv[sys.argv.index('--') + 1:] if '--' in sys.argv else []
    main(argv)
