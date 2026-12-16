import {
  DataTexture, LinearFilter, LinearMipmapLinearFilter, RepeatWrapping,
} from 'three';

// Periodic noise for both the incoming weather and capillary waves. Build a
// single mipmapped field so the GPU can filter it all the way to the horizon.
const SIDE = 256;
let tile: Uint8Array | undefined;
function weatherPixels() {
  const count = SIDE * SIDE;
  const cloud = new Float32Array(count);
  const chop = new Float32Array(count);
  let seed = 9037717;
  const random = () => {
    seed = (Math.imul(1664525, seed) + 1013904223) >>> 0;
    return seed / 4294967296 - .5;
  };
  const smooth = (t: number) => t * t * (3 - 2 * t);
  for (let n = 4; n <= 128; n *= 2) {
    const cells = Float32Array.from({ length: n * n }, random);
    const weight = Math.pow(4 / n, .68);
    for (let y = 0; y < SIDE; y++) {
      const v = y * n / SIDE, j = Math.floor(v), b = smooth(v - j);
      const r = j * n, s = (j + 1) % n * n;
      for (let x = 0; x < SIDE; x++) {
        const u = x * n / SIDE, i = Math.floor(u), a = smooth(u - i);
        const k = (i + 1) % n;
        const lo = cells[r + i] * (1 - a) + cells[r + k] * a;
        const hi = cells[s + i] * (1 - a) + cells[s + k] * a;
        const value = lo * (1 - b) + hi * b;
        cloud[y * SIDE + x] += value * weight;
        if (n >= 16) chop[y * SIDE + x] += value * weight;
      }
    }
  }
  const bytes = new Uint8ClampedArray(count * 4);
  for (let i = 0; i < count; i++) {
    const x = i % SIDE, row = i - x;
    bytes[i * 4] = 128 + (chop[row + (x + 1) % SIDE] - chop[row + (x + SIDE - 1) % SIDE]) * 900;
    bytes[i * 4 + 1] = 128 + (chop[(i + SIDE) % count] - chop[(i + count - SIDE) % count]) * 900;
    bytes[i * 4 + 2] = 128 + cloud[i] * 161;
    bytes[i * 4 + 3] = 128 + chop[i] * 380;
  }
  return new Uint8Array(bytes.buffer);
}

export function marineField() {
  const texture = new DataTexture(tile ??= weatherPixels(), SIDE, SIDE);
  texture.wrapS = texture.wrapT = RepeatWrapping;
  texture.magFilter = LinearFilter;
  texture.minFilter = LinearMipmapLinearFilter;
  texture.generateMipmaps = true;
  texture.needsUpdate = true;
  return texture;
}

export const weatherVertex = `
varying vec3 direction;
void main(){
  direction = position;
  gl_Position = projectionMatrix * vec4(mat3(viewMatrix) * position, 1.);
}`;

// Wind shear between the two altitudes pulls the wisps ahead of the cloud
// bank. Sampling the sunward edge of the bank gives each fold a lit rim.
export const weatherFragment = `
uniform sampler2D wind;
uniform float seconds, night;
uniform vec3 sun;
varying vec3 direction;
void main(){
  vec3 ray = normalize(direction);
  float y = ray.y;
  if (y < -.042) discard;
  vec2 air = ray.xz / (max(y, 0.) + .19);
  vec2 p = air * .183 - seconds * vec2(.0068,.0018) + cameraPosition.xz * .00065;
  vec2 shear = vec2(.004, -.0013) * seconds;
  vec2 curl = texture2D(wind, p*.58 - shear).ba - .5;
  vec2 body = p + .026*curl;
  vec4 field = texture2D(wind, body);
  float billow = texture2D(wind, p*2.13 + shear).b;
  float coverage = field.b*.63 + billow*.26 + field.a*.11;
  float high = texture2D(wind, p*vec2(.73,1.92) - shear*2.3).b;
  float bright = clamp(.58 + 4.6*(coverage - texture2D(wind,body+sun.xz*.053).b),0.,1.);
  float edge = smoothstep(.47,.60,coverage) * (1.-smoothstep(.59,.79,coverage));
  float glow = pow(max(0.,dot(sun,ray)),5.);
  vec3 shadow = mix(vec3(.22,.32,.44),vec3(.019,.036,.097),night);
  vec3 pearl = mix(vec3(1.07,.86,.68),vec3(.114,.195,.34),night);
  vec3 light = mix(vec3(1.62,.79,.27),vec3(.079,.43,.62),night);
  vec3 color = mix(shadow,pearl,.24 + bright*.76) + light*(glow*.66+edge*.22);
  float opacity = smoothstep(.455,.735,coverage) * mix(.80,.48,night);
  opacity += .23*smoothstep(.5,.83,high)*(1.-opacity);
  opacity *= smoothstep(.008,.145,y);
  // Curtains at magnetic dusk. Project onto a curved horizon rather than
  // screen UVs so the folds stay fixed in the landscape during an orbit.
  if(night > .5){
    vec2 q = ray.xz/max(.08,length(ray.xz));
    vec2 u = q*.46 + vec2(seconds*.007, seconds*.003);
    float wave = .177+.105*sin(q.x*5.+q.y*4.+seconds*.19)+.125*texture2D(wind,u).b;
    float fringe = texture2D(wind,u*2.8).a;
    float h = y-wave-.024*fringe;
    float strand = texture2D(wind,u*vec2(9.,6.)+h*.21).a;
    float aurora = smoothstep(-.065,.012,h)*exp(-max(h,0.)*8.)*(.33+fringe*.38+strand*.55);
    vec3 ribbon = mix(vec3(.035,.94,.77),vec3(.38,.22,.91),smoothstep(-.02,.19,h));
    float alpha = aurora*.57*(1.-opacity);
    color = (color*opacity + ribbon*alpha)/max(opacity+alpha,.001);
    opacity += alpha;
  }
  gl_FragColor = vec4(color,opacity);
  #include <colorspace_fragment>
}`;
