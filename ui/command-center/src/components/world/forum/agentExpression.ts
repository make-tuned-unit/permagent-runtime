import { BufferGeometry, Color, DoubleSide, DynamicDrawUsage, Float32BufferAttribute, MathUtils, Mesh, MeshBasicMaterial, Sphere, Vector3 } from 'three';
import type { AgentLookId } from '../shared/agentLook';
import type { OpticShaderBinding } from './heroOptic';

type Character = {
  // Half extents and offsets in millimetres on the v4 visor.
  eyes: [width: number, height: number, spacing: number];
  smile: [width: number, lift: number, skew: number];
  brow: number;
  shape?: 'square' | 'almond';
  cheeks?: 'dots' | 'stripes';
};

const characters: Record<AgentLookId, Character> = {
  henry:              { eyes: [37, 47, 78], smile: [57, 27,  2], brow:  3 },
  librarian:          { eyes: [41, 34, 79], smile: [45, 17,  4], brow:  7, shape: 'almond', cheeks: 'dots' },
  reader:             { eyes: [40, 41, 86], smile: [43, 21, -2], brow: -5, cheeks: 'dots' },
  watcher:            { eyes: [46, 32, 78], smile: [53, 19,  0], brow:  0, shape: 'square' },
  steward:            { eyes: [37, 39, 82], smile: [54, 21, -5], brow: -6, shape: 'square', cheeks: 'dots' },
  strix:              { eyes: [44, 45, 84], smile: [42, 23,  0], brow:  0, cheeks: 'stripes' },
  financier:          { eyes: [39, 35, 80], smile: [46, 18, -6], brow: -8, shape: 'almond' },
  forecaster:         { eyes: [38, 45, 82], smile: [49, 24,  4], brow:  6, cheeks: 'dots' },
  council:            { eyes: [37, 40, 79], smile: [50, 20,  0], brow:  0, shape: 'almond', cheeks: 'stripes' },
  polybot:            { eyes: [40, 40, 78], smile: [56, 25,  5], brow:  5, shape: 'square', cheeks: 'stripes' },
  picker:             { eyes: [35, 46, 78], smile: [55, 28, -4], brow: -6, cheeks: 'dots' },
  growth_measurement: { eyes: [40, 43, 80], smile: [58, 27,  0], brow:  2, cheeks: 'stripes' },
};

const white = new Color('#ffffff'), pupil = new Color('#101f36'), blush = new Color('#ff887e');
const clamp = MathUtils.clamp;
const columns = 20, rows = 4;
const steps = Array.from({ length: columns + 1 }, (_, i) => -Math.cos(Math.PI * i / columns));

/** A single indexed mesh follows the convex visor. Each lens, reflection and
 * curved stroke is a small surface patch, with a fixed topology through blinks.
 * Only changed poses upload vertices. No canvases, animated textures or timers. */
export function createAgentExpression(id: AgentLookId, hue: string, intensity: number) {
  const character = characters[id];
  const [width, height, spacing] = character.eyes;
  const [grin, lift, skew] = character.smile;
  const iris = new Color(hue), edge = new Color(), lip = new Color();
  const geometry = new BufferGeometry();
  const material = new MeshBasicMaterial({ vertexColors: true, side: DoubleSide, toneMapped: false });
  const mesh = new Mesh(geometry, material);
  mesh.name = 'AgentExpression';
  // Leave generous bounds for looks in either direction and a wide open vowel.
  geometry.boundingSphere = new Sphere(new Vector3(0, 0, .26), .21);
  let positions: Float32BufferAttribute, colors: Float32BufferAttribute;
  let vertex = 0, painting = true;

  function patch(cx: number, cy: number, z: number, rx: number, ry: number, color: Color,
    bend = 0, tilt = 0, power = .5, dome = 0, bottom = color) {
    if (!positions) { vertex += (columns + 1) * (rows + 1); return; }
    for (let col = 0; col <= columns; col++) {
      const u = steps[col], a = 1 - u * u;
      const x = cx + u * rx, center = cy + bend * u * u + tilt * u;
      const radius = ry * Math.pow(a, power);
      for (let row = 0; row <= rows; row++) {
        const f = row / rows, v = 2 * f - 1;
        const y = center + radius * v;
        // Ellipsoid fitted to the v4 faceplate in Head coordinates (mm).
        const depth = Math.sqrt(75822.32 - .79165 * x * x - .932876 * y * y + 36.35 * y);
        positions.setXYZ(vertex, x * .001, y * .001, (depth + z + dome * a * (1 - v * v)) * .001);
        if (painting) colors.setXYZ(vertex,
          bottom.r + f * (color.r - bottom.r), bottom.g + f * (color.g - bottom.g), bottom.b + f * (color.b - bottom.b));
        vertex++;
      }
    }
  }

  let joy = 0, gaze = 0, open = 1, speech = 0, span = 50;
  function sculpt() {
    vertex = 0;
    for (let side = -1; side <= 1; side += 2) {
      const x = side * spacing + gaze * .36;
      const y = 38 + 4 * joy;
      const h = height * open * (1 - .09 * joy);
      const power = character.shape === 'square' ? .26 : character.shape === 'almond' ? .68 : .5;
      const blink = clamp((.52 - open) / .42, 0, 1);
      const arc = -blink * 15;
      const r = width * (1 + .03 * joy);
      const look = x - side * 2 + gaze * .52;
      // Rounded lens with a darker upper limb, large pupil and twin glints.
      patch(x, y, 4, r, h * (1 - blink) + 8 * blink, iris, arc, 0, power, 2, edge);
      patch(look, y + open * 3, 7, r * .65, h * .72 * (1 - blink), pupil, arc, 0, power, 1.7);
      patch(look - 10, y + h * .43, 10, 11, 11 * open * (1 - blink), white);
      patch(look + 10, y - h * .15, 10, 5, 5 * open * (1 - blink), white);
      patch(x, 53 + height + side * character.brow + 9 * joy - blink * 12, 4,
        r * .76, 5.4, iris, -10, -side * 3, .34);
      const cheekX = side * (id === 'polybot' ? 103 : 119), cheekY = -31 + joy * 7;
      if (character.cheeks === 'dots') {
        for (let i = -1; i <= 1; i++) patch(cheekX + i * 14, cheekY - (i === 0 ? 6 : 0), 4, 5, 5, blush);
      } else if (character.cheeks === 'stripes') {
        for (let i = -1; i <= 1; i++) patch(cheekX + i * 13, cheekY, 4, 4, 7, blush, 0, 5);
      } else {
        patch(cheekX, cheekY, 4, 21 + joy * 3, 8, blush, 0, side * 3);
      }
    }
    // Preserve upturned corners as the vowel opens and round the lips on O.
    const round = clamp((50 - span) / 23, 0, 1);
    const rise = (lift + joy * 7) * (1 - .75 * round);
    patch(0, -65 - speech * .24, 5, grin + joy * 9 + (span - 50), 7 + speech * .74 + joy * 2,
      lip, rise, skew, .32 + .23 * round);
    patch(0, -65 - speech * .24, 7, grin + joy * 9 + (span - 50) - 8, speech * .69,
      pupil, rise * .75, skew, .6);
  }

  sculpt(); // Count each character's patches once, including its cheek pattern.
  positions = new Float32BufferAttribute(vertex * 3, 3).setUsage(DynamicDrawUsage);
  colors = new Float32BufferAttribute(vertex * 3, 3);
  const indices: number[] = [];
  for (let i = 0; i < vertex; i++) {
    if (i % (rows + 1) === rows || Math.floor(i / (rows + 1)) % (columns + 1) === columns) continue;
    const next = i + rows + 1;
    indices.push(i, next, i + 1, i + 1, next, next + 1);
  }
  geometry.setAttribute('position', positions);
  geometry.setAttribute('color', colors);
  geometry.setIndex(indices);

  let dirty = false;
  const binding: OpticShaderBinding = {
    updateState(tint, strength) {
      iris.set(tint);
      edge.copy(iris).multiply(iris).multiplyScalar(.62);
      lip.copy(iris).lerp(white, .36);
      material.color.setScalar(clamp(.53 + strength * .65, .65, 1.15));
      painting = true;
      sculpt();
      painting = false;
      colors.needsUpdate = true;
      positions.needsUpdate = true;
    },
    greet(active, dt, reduced) {
      const target = active ? 1 : 0;
      if (joy === target) return;
      joy = reduced || Math.abs(target - joy) < .005 ? target : MathUtils.damp(joy, target, active ? 12 : 6, dt);
      dirty = true;
    },
    updatePose(pose) {
      const shift = clamp(Math.round(pose.eyesX * 1000), -13, 13);
      const aperture = clamp(Math.round(pose.eyesY * 100) / 100, 0, 1.1);
      const vowel = clamp(Math.round(pose.mouth.h * 1000) - 4, 0, 36);
      const w = vowel ? clamp(Math.round(pose.mouth.w * 1000), 27, 56) : 50;
      if (!dirty && shift === gaze && aperture === open && vowel === speech && w === span) return;
      gaze = shift; open = aperture; speech = vowel; span = w;
      sculpt();
      positions.needsUpdate = true;
      dirty = false;
    },
  };
  binding.updateState(hue, intensity);
  return { mesh, binding };
}
