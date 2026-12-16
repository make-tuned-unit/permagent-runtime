import { DoubleSide, ShaderMaterial } from 'three';
import { marineField } from './marineField';

export function cascadeMaterial(time: { value: number }, night: boolean) {
  const wind = marineField();
  const sheet = new ShaderMaterial({
    side: DoubleSide, forceSinglePass: true, transparent: true, depthWrite: false,
    uniforms: { uTime: time, night: { value: Number(night) }, wind: { value: wind } },
    vertexShader: `
      varying vec2 vUv;
      varying vec3 vWorld;
      uniform float uTime;
      void main(){
        vUv = uv;
        float fall = 1.-uv.y;
        float t = sqrt(fall)*.488 - uTime;
        vec3 p = position;
        p.z += sin(fall*3.14159)*(.018*sin(uv.x*25.+t*11.)+.011*sin(uv.x*63.-t*7.));
        vWorld = (modelMatrix*vec4(p,1.)).xyz;
        gl_Position = projectionMatrix*modelViewMatrix*vec4(p,1.);
      }`,
    fragmentShader: `
      varying vec2 vUv;
      varying vec3 vWorld;
      uniform float uTime, night;
      uniform sampler2D wind;
      void main(){
        float x = vUv.x, fall = 1.-vUv.y;
        // Time of flight through 1.17 metres in Earth gravity. Spacing
        // between neighbouring packets stretches towards the foot of the fall.
        float travel = .488*sqrt(fall) - uTime;
        vec4 streams = texture2D(wind, vec2(x*1.32,.09*travel));
        vec2 drift = vec2(.009,.025)*(streams.rg-.5);
        vec4 threads = texture2D(wind, vec2(x*3.6,.46*travel)+drift);
        vec4 spray = texture2D(wind, vec2(x*1.76,travel*1.04)+drift);
        float thickness = .5*streams.b+.3*threads.b+.2*threads.a;
        float edge = smoothstep(.0,.032,min(x,1.-x)+.024*(spray.a-.5)*fall);
        float bubbles = smoothstep(.42,.77,thickness+.12*fall)*(.5+.5*spray.a);
        float impact = smoothstep(.65,1.,fall+.25*(spray.b-.5));
        float rim = pow(1.-fall,13.);
        vec3 view = normalize(cameraPosition-vWorld);
        vec3 normal = normalize(vec3((threads.a-.5)*.78,(spray.g-.5)*.58+rim,1.));
        vec3 reflected = reflect(-view,normal);
        float silver = smoothstep(.07,.9,reflected.y*.64+.55*threads.a+.22);
        float fire = pow(max(0.,dot(reflected,normalize(vec3(-.77,.47,.43)))),48.);
        vec3 green = mix(vec3(.018,.185,.182),vec3(.004,.04,.122),night);
        vec3 foam = mix(vec3(.97,1.16,1.09),vec3(.19,.72,.89),night);
        vec3 glow = mix(vec3(1.7,1.18,.64),vec3(.4,1.26,1.8),night);
        vec3 color = mix(green,foam,clamp(.52*silver+.57*bubbles+impact*.49,.0,1.));
        color += glow*(.72*fire+rim*(.19+.4*threads.b));
        float opacity = clamp(.28+.23*streams.b+.41*bubbles+.36*impact+.21*rim+.23*silver,.18,.98);
        gl_FragColor = vec4(color,opacity*edge);
        #include <tonemapping_fragment>
        #include <colorspace_fragment>
      }`,
  });
  sheet.addEventListener('dispose', () => wind.dispose());
  return sheet;
}
