import { BufferGeometry, Color, DoubleSide, DynamicDrawUsage, Float32BufferAttribute, MathUtils, Mesh, MeshBasicMaterial, Sphere, Vector3 } from 'three';
import type { AgentLookId } from '../shared/agentLook';
import { createFacePose, type FacePose } from './agentFace';
import type { OpticShaderBinding } from './heroOptic';

type Character = {
  // Half extents and offsets in millimetres on the v4 visor.
  eyes: [width: number, height: number, spacing: number];
  mouth: [width: number, lift: number, skew: number];
  brow: number;
  shape?: 'square' | 'almond';
  cheeks?: 'dots' | 'stripes';
};

const characters: Record<AgentLookId, Character> = {
  henry:              { eyes: [37, 47, 78], mouth: [57, 27,  2], brow:  3 },
  librarian:          { eyes: [41, 34, 79], mouth: [45, 17,  4], brow:  7, shape: 'almond', cheeks: 'dots' },
  reader:             { eyes: [40, 41, 86], mouth: [43, 21, -2], brow: -5, cheeks: 'dots' },
  watcher:            { eyes: [46, 32, 78], mouth: [53, 19,  0], brow:  0, shape: 'square' },
  steward:            { eyes: [37, 39, 82], mouth: [54, 21, -5], brow: -6, shape: 'square', cheeks: 'dots' },
  strix:              { eyes: [44, 45, 84], mouth: [42, 23,  0], brow:  0, cheeks: 'stripes' },
  financier:          { eyes: [39, 35, 80], mouth: [46, 18, -6], brow: -8, shape: 'almond' },
  forecaster:         { eyes: [38, 45, 82], mouth: [49, 24,  4], brow:  6, cheeks: 'dots' },
  council:            { eyes: [37, 40, 79], mouth: [50, 20,  0], brow:  0, shape: 'almond', cheeks: 'stripes' },
  polybot:            { eyes: [40, 40, 78], mouth: [56, 25,  5], brow:  5, shape: 'square', cheeks: 'stripes' },
  picker:             { eyes: [35, 46, 78], mouth: [55, 28, -4], brow: -6, cheeks: 'dots' },
  growth_measurement: { eyes: [40, 43, 80], mouth: [58, 27,  0], brow:  2, cheeks: 'stripes' },
};

const white = new Color('#ffffff'), pupil = new Color('#101f36'), blush = new Color('#ff887e');
const clamp = MathUtils.clamp;
const columns = 20, rows = 4;
const steps = Array.from({ length: columns + 1 }, (_, i) => -Math.cos(Math.PI * i / columns));
const channels = Object.keys(createFacePose()) as (keyof FacePose)[];

/** A single indexed mesh follows the convex visor. Each lens, reflection and
 * curved stroke is a small surface patch, with a fixed topology through blinks.
 * Only changed poses upload vertices. No canvases, animated textures or timers. */
export function createAgentExpression(id: AgentLookId, hue: string, intensity: number) {
  const character = characters[id];
  const [width, height, spacing] = character.eyes;
  const [mouthWidth, lift, skew] = character.mouth;
  const iris = new Color(hue), edge = new Color(), reflection = new Color(), lip = new Color();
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

  const face = createFacePose();
  let gaze = 0, open = 1, speech = 0, span = 50, mouthStart = 0;
  function sculptEyes() {
    vertex = 0;
    const joy = Math.max(0, face.curve);
    const blink = clamp((.52 - open) / .42, 0, 1);
    const power = character.shape === 'square' ? .26 : character.shape === 'almond' ? .68 : .5;
    // Mirror a questioning look for the characters whose higher brow is on the left.
    const handed = character.brow < 0 ? -1 : 1;
    for (let side = -1; side <= 1; side += 2) {
      const liftSide = side * handed * face.asymmetry;
      const x = side * spacing + gaze * .36;
      const y = 36 + 5 * joy + face.gazeY * 4;
      const h = height * open * (1 + .29 * face.lids + .065 * liftSide);
      const arc = -blink * (11 + 7 * joy);
      const r = width * (1 + .03 * joy);
      const look = x - side * 2 + gaze * .52;
      const pupilY = y + h * (.04 + face.gazeY * .23);
      const dilation = 1 + face.pupil * .17;
      const lensHeight = h * (1 - blink) + 7 * blink;
      const eyeTilt = side * face.slope * 7 * (1 - blink);
      // The lower rim catches the sky. The two pinlights travel with the pupil
      // and fold into the closing lid instead of hovering in front of it.
      patch(x, y, 4, r, lensHeight, edge, arc, eyeTilt, power, 2, iris);
      patch(look, pupilY, 7, r * .62 * dilation, h * .67 * dilation * (1 - blink), pupil,
        arc, eyeTilt * .6, power, 1.7, reflection);
      const glint = Math.min(1, h / 33) * (1 - blink);
      patch(look - 9, pupilY + h * .34, 10, 10 * glint, 10 * glint, white);
      patch(look + 10, pupilY - h * .19, 10, 4.5 * glint, 4.5 * glint, white);
      const tilt = side * face.slope * 14 + gaze * .21;
      const browY = Math.max(y + lensHeight + 13 + .52 * Math.abs(tilt),
        58 + height + side * character.brow * .73 + 16 * face.brow + 14 * liftSide
        + side * gaze * .48 - blink * 10);
      patch(x, browY, 4, r * .8, 5.5, iris, -8 - face.brow * 4, tilt, .34);
      const cheekX = side * (id === 'polybot' ? 103 : 119), cheekY = -31 + joy * 7;
      if (character.cheeks === 'dots') {
        for (let i = -1; i <= 1; i++) patch(cheekX + i * 14, cheekY - (i === 0 ? 6 : 0), 4, 5, 5, blush);
      } else if (character.cheeks === 'stripes') {
        for (let i = -1; i <= 1; i++) patch(cheekX + i * 13, cheekY, 4, 4, 7, blush, 0, 5);
      } else {
        patch(cheekX, cheekY, 4, 21 + joy * 3, 8, blush, 0, side * 3);
      }
    }
    mouthStart = vertex;
  }

  function sculptMouth() {
    vertex = mouthStart;
    // A straight, sealed stroke at rest. Vowels control the aperture and
    // gradually take over the width and curvature, especially for a round O.
    const round = clamp((50 - span) / 23, 0, 1);
    const articulation = clamp(speech / 9, 0, 1);
    const expression = 1 - articulation * (.57 + .43 * round);
    const rest = mouthWidth * (.84 + .27 * face.width);
    const rx = rest + (span - rest) * articulation;
    const rise = lift * face.curve * expression;
    // During an ambient glance the mouth follows the eye spring with a
    // slight asymmetrical press. No extra clock or ambient wakeups.
    const slant = (skew * Math.abs(face.curve) + face.skew * 10 + gaze * .34) * expression;
    const y = -57 - rise * .35 - speech * .36;
    patch(0, y, 5, rx, 6 + speech * .68, lip, rise, slant, .3 + .2 * round);
    patch(0, y, 7, rx - 7, speech * .62, pupil, rise * .72, slant * .86, .56);
  }

  sculptEyes(); // Count each character's patches once, including its cheek pattern.
  sculptMouth();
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

  let currentTint = '';
  const binding: OpticShaderBinding = {
    updateState(tint, strength) {
      material.color.setScalar(clamp(.53 + strength * .65, .65, 1.15));
      if (currentTint === tint) return;
      currentTint = tint;
      iris.set(tint);
      edge.copy(iris).multiply(iris).multiplyScalar(.62);
      reflection.copy(pupil).lerp(iris, .08);
      lip.copy(iris).lerp(white, .36);
      painting = true;
      sculptEyes();
      sculptMouth();
      painting = false;
      colors.needsUpdate = true;
      positions.needsUpdate = true;
    },
    updatePose(pose) {
      const shift = Number.isFinite(pose.eyesX) ? clamp(Math.round(pose.eyesX * 1000), -13, 13) : 0;
      const aperture = Number.isFinite(pose.eyesY) ? clamp(Math.round(pose.eyesY * 100) / 100, 0, 1.1) : 1;
      const vowel = Number.isFinite(pose.mouth.h) ? clamp(Math.round(pose.mouth.h * 1000) - 4, 0, 36) : 0;
      const w = vowel && Number.isFinite(pose.mouth.w) ? clamp(Math.round(pose.mouth.w * 1000), 27, 56) : 50;
      // Copy the channel values because the motion driver reuses its pose.
      let expressionChanged = false;
      for (const key of channels) {
        const raw = pose.face[key];
        const value = Number.isFinite(raw) ? clamp(Math.round(raw * 100) / 100, -1, 1) : 0;
        if (face[key] !== value) { face[key] = value; expressionChanged = true; }
      }
      const eyesChanged = expressionChanged || shift !== gaze || aperture !== open;
      const mouthChanged = expressionChanged || shift !== gaze || vowel !== speech || w !== span;
      if (!eyesChanged && !mouthChanged) return;
      gaze = shift; open = aperture; speech = vowel; span = w;
      if (eyesChanged) sculptEyes();
      if (mouthChanged) sculptMouth();
      positions.needsUpdate = true;
    },
  };
  binding.updateState(hue, intensity);
  return { mesh, binding };
}
