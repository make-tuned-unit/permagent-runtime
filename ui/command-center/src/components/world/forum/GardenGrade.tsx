import { useEffect, useMemo } from 'react';
import { BlendFunction, Effect } from 'postprocessing';
import { Uniform } from 'three';

// Inline with the colour effects in the existing post pass. No depth reads,
// history buffers, temporal sampling or additional full-resolution targets.
// AgX has already compressed the scene highlights. Keep luminous gate details,
// protect the night sky and let peripheral stone and foliage recede.
export const gardenGradeFragment = /* glsl */`
uniform float twilight;

void mainImage(const in vec4 source, const in vec2 uv, out vec4 result) {
  vec3 c = max(vec3(0.), source.rgb);
  float y = dot(c, vec3(.2126, .7152, .0722));
  float light = smoothstep(.09, .78, y);
  float mid = 4. * clamp(y, 0., 1.) * (1. - clamp(y, 0., 1.));

  vec3 shade = mix(vec3(.86, 1.01, 1.11), vec3(.93, 1.02, 1.12), twilight);
  vec3 sun = mix(vec3(1.055, 1.019, .947), vec3(1.06, 1.015, .975), twilight);
  vec3 toned = mix(vec3(y), c, 1. + mid * mix(.145, .095, twilight));
  toned *= mix(shade, sun, light);
  toned *= 1. + (light - .38) * (.14 - .065 * twilight) * mid;

  vec2 p = (uv - vec2(.5, .52)) * vec2(1.82, 2.04);
  float falloff = smoothstep(.22, 1.95, dot(p, p));
  toned *= 1. - falloff * mix(.31, .23, twilight) * (1. - light * .54);
  result = vec4(clamp(toned, 0., 1.), source.a);
}`;

export function GardenGrade({ night }: { night: boolean }) {
  const effect = useMemo(() => new Effect('GardenGrade', gardenGradeFragment, {
    blendFunction: BlendFunction.NORMAL,
    uniforms: new Map([['twilight', new Uniform(Number(night))]]),
  }), [night]);
  // r3f overwrites `dispose` on a primitive with null (that is what dispose={null} means), so release through the prototype.
  useEffect(() => () => Effect.prototype.dispose.call(effect), [effect]);
  return <primitive object={effect} dispose={null}/>;
}
