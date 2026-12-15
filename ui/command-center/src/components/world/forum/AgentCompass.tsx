import { type Ref, useMemo } from 'react';
import { Color, type Mesh } from 'three';

// One plane replaces the selected agent's old solid hoop in both rigs.
// Align the north mark with the presented heading. Only a confirmed daemon
// work state lights the inner track. No time-driven work or extra lights.
const compassVertex = `
varying vec2 dial;
void main() {
  dial = position.xy;
  gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.);
}`;
const compassFragment = `
varying vec2 dial;
uniform vec3 ink;
uniform float working;
void main() {
  float radius = length(dial);
  float aa = max(.001, fwidth(radius));
  float edge = abs(radius - .49);
  float rim = 1. - smoothstep(.005, .005 + aa, edge);
  float track = 1. - smoothstep(.002, .002 + aa, abs(radius - .44));
  float radial = min(abs(dial.x), abs(dial.y));
  float tick = (1. - smoothstep(.008, .008 + aa, radial)) * (1. - smoothstep(.055, .055 + aa, edge));
  float forward = 1. - smoothstep(.038, .038 + aa, abs(dial.x) + abs(dial.y + .57) * .8);
  float shine = max(max(rim, tick), max(forward, track * (.35 + .65 * working)));
  float glow = .33 * exp(-edge * 24.);
  float shadow = .54 * (1. - smoothstep(.15, .46, radius));
  vec3 color = mix(vec3(.012,.014,.028), ink, min(1., shine + glow * 3.));
  color += ink * (working * track + forward);
  gl_FragColor = vec4(color, min(.95, shine + glow + shadow));
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;

export function AgentCompass({ marker, color, working }: { marker: Ref<Mesh>; color: string; working: boolean }) {
  const uniforms = useMemo(() => ({
    ink: { value: new Color(color) },
    working: { value: Number(working) },
  }), [color, working]);
  return <mesh ref={marker} name="Selected agent compass" rotation-x={-Math.PI / 2} position-y={.028} raycast={() => {}}>
    <planeGeometry args={[1.28, 1.28, 16, 16]} />
    <shaderMaterial uniforms={uniforms} vertexShader={compassVertex} fragmentShader={compassFragment}
      transparent depthWrite={false} />
  </mesh>;
}
