import { LatheGeometry, TorusGeometry, Vector2, type MeshStandardMaterial } from 'three';
import type { DetailBuilder } from './habitatGeometry';
import { GARDEN_GATE } from './meshPortal';

// The two bronze guides at the Agora threshold meet the outer band of this
// compass. Everything is measured on the actual terrace, including the join
// between the paving and the sloping path. There are no floating decal planes.
const centreZ = 1.14;
// Bottom X, top X and the depths at which each bend begins and ends. The
// western path rounds the commons planter, the eastern clears the basin.
export const TERRACE_PATHS = {
  archive: [-8.4, -6.2, 8.42, 10.16],
  observatory: [7, 3.6, 9.6, 14],
} as const;
const pathVector = (path: readonly number[]) => `vec4(${path.map(n => n.toFixed(2)).join(',')})`;

const pavingFunctions = /* glsl */`
  varying vec2 vCourtXZ;

  float courtBand(float distanceToEdge, float pixel) {
    return 1. - smoothstep(-pixel, pixel, distanceToEdge);
  }

  // A pair of paved routes winds between the beds. Keep them flush with the
  // traversable grade: the transverse joints belong to slabs, not stair risers.
  void terracePaths(vec2 p, float pixel, inout vec3 stone, inout vec3 inlay) {
    float uphill = -p.y;
    if (uphill < 7.96 || uphill > 14.04) return;
    vec4 route = p.x > 0. ? ${pathVector(TERRACE_PATHS.observatory)} : ${pathVector(TERRACE_PATHS.archive)};
    float centre = mix(route.x, route.y, smoothstep(route.z, route.w, uphill));
    float across = p.x-centre;
    float edge = abs(across);
    if (edge > 1.22) return;
    float lane = courtBand(edge-1.12,pixel) * courtBand(abs(uphill-11.)-3.,pixel);
    float course = (uphill-8.)*3.;
    float offset = .36 * mod(floor(course),2.);
    float transverse = abs(fract(course+.5)-.5)/3.;
    float staggered = abs(fract((across+offset)/.72+.5)-.5)*.72;
    float joint = courtBand(min(transverse,staggered)-.015, pixel);
    float bevel = courtBand(abs(transverse-.033)-.014, pixel);
    float fine = 1.-smoothstep(.025,.11,pixel);
    vec3 travertine = mix(stone, vec3(.64,.53,.36), .61);
    stone = mix(stone, travertine*(1.+fine*(.16*bevel-.67*joint)), lane);
    inlay.x = lane*courtBand(.93-edge,pixel);
    inlay.y = lane*courtBand(abs(edge-.966)-.022,pixel);
    inlay.z = .85;
  }

  // Glazed stone, brass, facet brightness. Filter the cuts before the grazing
  // view along the garden path compresses them below a pixel.
  vec3 compassInlay(vec2 p, float pixel) {
    float r = length(p);
    if (r > 2.78 || pixel > .12) return vec3(0.);
    float fade = 1. - smoothstep(.045, .12, pixel);

    // The two halves of each point are cut from differently oriented slabs.
    vec2 a = abs(p);
    vec2 b = abs(vec2(p.x + p.y, p.x - p.y)) * .707107;
    float cardinal = min(a.x,a.y) + .20 * max(a.x,a.y) - .37;
    float diagonal = min(b.x,b.y) + .18 * max(b.x,b.y) - .23;
    float rose = min(cardinal, diagonal);
    float facets = mix(.58, 1., smoothstep(-pixel, pixel,
      (cardinal < diagonal ? p.x*p.y : p.x*p.x - p.y*p.y)));

    float jade = max(courtBand(rose, pixel), courtBand(abs(r-2.28)-.20, pixel));
    float brass = max(courtBand(abs(rose)-.018, pixel), courtBand(r-.17, pixel));
    brass = max(brass, courtBand(abs(r-2.69)-.019, pixel));
    brass = max(brass, courtBand(abs(abs(r-2.28)-.20)-.016, pixel));
    if (r > 1.96 && r < 2.60) {
      // Quarter-hour divisions and longer hour marks. Work in arc length
      // so the joints keep the same width as the rings they abut.
      float hour = atan(p.y, p.x) * 1.90985932;
      float major = abs(fract(hour+.5)-.5);
      float minor = abs(fract(4.*hour+.5)-.5);
      float hand = max(major*1.1938-.032, abs(r-2.30)-.145);
      float tick = max(minor*.29845-.014, abs(r-2.38)-.065);
      brass = max(brass, courtBand(min(hand,tick), pixel));
    }
    return vec3(jade*fade, brass*fade, mix(facets, 1., smoothstep(1.86,2.04,r)));
  }
`;

/** Use the photographed stone's grain on the cut pieces. Keep its normal and
 * roughness at full strength outside the inlays. All three channels share a
 * single mask, in the existing paving draw, with no extra texture fetch. */
export function fitCourtPaving(paving: MeshStandardMaterial) {
  const projectSurface = paving.onBeforeCompile;
  paving.onBeforeCompile = (shader, renderer) => {
    projectSurface(shader, renderer);
    shader.vertexShader = 'varying vec2 vCourtXZ;\n' + shader.vertexShader.replace(
      '#include <begin_vertex>',
      `#include <begin_vertex>
       vCourtXZ = (modelMatrix*vec4(position, 1.)).xz;`,
    );
    shader.fragmentShader = pavingFunctions + shader.fragmentShader
      .replace('#include <color_fragment>', `
        #include <color_fragment>
        float stoneLuminance = dot(diffuseColor.rgb, vec3(.2126,.7152,.0722));
        diffuseColor.rgb = mix(diffuseColor.rgb, stoneLuminance*vec3(1.08,1.035,.95), .66)*1.65;
        vec2 courtPixel = fwidth(vCourtXZ);
        float coverageRadius = max(.0005, .52*max(courtPixel.x, courtPixel.y));
        vec3 inlay = compassInlay(vCourtXZ - vec2(${GARDEN_GATE.x}, ${centreZ}), coverageRadius);
        terracePaths(vCourtXZ, coverageRadius, diffuseColor.rgb, inlay);
        float grain = clamp(.63 + stoneLuminance, .55, 1.25);
        diffuseColor.rgb = mix(diffuseColor.rgb, vec3(.044,.185,.178)*inlay.z*grain, inlay.x);
        diffuseColor.rgb = mix(diffuseColor.rgb, vec3(.87,.49,.16)*grain, inlay.y);
      `)
      .replace('#include <metalnessmap_fragment>', `
        #include <metalnessmap_fragment>
        roughnessFactor = mix(roughnessFactor, .43, inlay.x);
        roughnessFactor = mix(roughnessFactor, .29, inlay.y);
        metalnessFactor = mix(metalnessFactor, .58, inlay.y);
      `)
      .replace('#include <normal_fragment_maps>', `
        #include <normal_fragment_maps>
        normal = normalize(mix(normal, nonPerturbedNormal, max(.45*inlay.x, .84*inlay.y)));
      `);
  };
  paving.customProgramCacheKey = () => 'habitat-solar-court-v1';
}

type Finish = Record<'bronze' | 'glass' | 'glow' | 'dark', MeshStandardMaterial>;

/** A physical counterpart to the four-point star, meridian and orbit in
 * solarCompass.svg. The oculus hangs from the crown of the great arch. */
export function* buildSolarCrest(b: DetailBuilder, { bronze, glass, glow, dark }: Finish) {
  const y = 9.34, z = -11.32;
  for (const side of [-1, 1]) {
    yield;
    // Two diverging struts are pinned into the stone hoops above the cutouts.
    b.tube([[side*.87,y+.99,z], [side*2.3,11.58,-11.5]], .072, bronze);
    b.tube([[side*1.24,y+.38,z], [side*5.58,10.62,-11.5]], .058, bronze);
    b.sphere([side*2.3,11.58,-11.22],[.16,.16,.11],bronze,[12,8]);
  }
  yield;
  b.ring([0,y,z], 1.30, .083, bronze, [0,0,0]);
  b.ring([0,y,z], 1.17, .055, glass, [0,0,0]);
  b.ring([0,y,z], .96, .023, bronze, [0,0,0]);
  // The orbit passes behind the star on its far side and in front on the
  // near side. Both faces stay legible on the return from the observatory.
  const orbit = new TorusGeometry(2.03,.035,6,72);
  orbit.rotateX(1.18);
  b.add(orbit, [0,y,z], [1,1,1], bronze, [0,0,.45]);
  b.sphere([2.03*Math.cos(.45), y+2.03*Math.sin(.45), z],[.122,.122,.122],glow);
  for (let i=0; i<48; i++) {
    yield;
    const angle=i*Math.PI/24, c=Math.cos(angle), s=Math.sin(angle);
    const major=i%4===0;
    b.box([c*1.065, y+s*1.065, z], [major?.21:.13, major?.066:.033, .065],
      major ? glow : bronze, [0,0,angle]);
  }
  // Turn a pair of intersecting, faceted spindles. The recessed glass boss
  // and its lamp catch highlights as the camera walks beneath the arch.
  for (const angle of [0,Math.PI/2]) {
    yield;
    const spindle = new LatheGeometry([[0,-.99],[.058,-.78],[.108,-.48],[.23,-.23],
      [.29,0],[.23,.23],[.108,.48],[.058,.78],[0,.99]].map(([r,h])=>new Vector2(r,h)), 8);
    b.add(spindle,[0,y,z],[1,1,.68],bronze,[0,0,angle]);
  }
  b.sphere([0,y,z],[.35,.35,.26],dark);
  b.sphere([0,y,z],[.275,.275,.295],glass);
  b.sphere([0,y,z],[.16,.16,.32],glow);
}

/** Mount each lamp through the centre of an actual longitudinal timber.
 * The faceted opal sleeve sits between turned metal caps. Opaque glass is
 * intentional here: the lamp reads at night without another alpha pass. */
export function* buildArborLamps(b: DetailBuilder, { bronze, glass, glow }: Omit<Finish, 'dark'>) {
  const z = 1.30;
  for (const [slat, y] of [[1, 2.66], [4, 2.54], [8, 2.72]]) {
    yield;
    const x = -7 + slat*.6;
    const timber = 3.6 + (1 - Math.abs(x+4)/4)*.25;
    const rod = timber - y - .25;
    b.cylinder([x, timber-.055, z],.066,.07,bronze,.052);
    b.cylinder([x, timber-rod/2, z],.009,rod,bronze);
    const turn = (profile: [number, number][], finish: MeshStandardMaterial) => {
      const path = profile.map(([r,h]) => new Vector2(r,h));
      b.add(new LatheGeometry(path, 12), [x,y,z], [1,1,1], finish);
    };
    turn([[.068,-.17],[.112,-.10],[.112,.10],[.068,.17]], glow);
    turn([[.012,-.245],[.064,-.21],[.111,-.164],[.14,-.149],[.14,-.128],[0,-.128]], bronze);
    turn([[0,.128],[.15,.128],[.15,.155],[.105,.165],[.074,.203],[.035,.205],[.023,.270],[0,.270]], bronze);
    turn([[.076,.200],[.087,.214],[.043,.245],[.019,.249]], glass);
    b.sphere([x,y-.24,z],[.033,.055,.033],glass,[8,6]);
    yield;
    for(let i=0;i<6;i++) {
      const a=i*Math.PI/3;
      b.box([x+Math.sin(a)*.124,y,z+Math.cos(a)*.124],[.012,.275,.017],bronze,[0,a,0]);
    }
  }
}
