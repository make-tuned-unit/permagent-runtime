import { useMemo } from 'react';
import { WATER_COURT } from './habitatWaterFlow';
import { skyHash } from './skyMotion';

const count = 340;
const splashVertex = `
uniform float seconds;
varying float energy;
void main(){
  float phase = fract(position.x*791.21);
  float vy = .68+1.38*pow(position.z,3.);
  float life = 2.*vy/9.81;
  float t = mod(seconds+phase,life);
  vec3 p = vec3(position.x+.22*(phase-.5)*t, t*(vy-4.905*t), position.y*t);
  vec4 v = modelViewMatrix*vec4(p,1.);
  gl_Position=projectionMatrix*v;
  float size = (2.+phase*6.)/max(.4,-v.z);
  gl_PointSize = clamp(size,.8,6.);
  energy = smoothstep(.24,1.,size)*sin(3.14159*t/life);
}`;
const splashFragment = `
uniform float night;
varying float energy;
void main(){
  vec2 q=gl_PointCoord*2.-1.;
  float alpha=(1.-smoothstep(.06,1.,dot(q,q)))*energy;
  gl_FragColor=vec4(mix(vec3(1.4,1.6,1.48),vec3(.4,1.,1.65),night),alpha);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;

export function CascadeSpray({ time, night }: { time: { value: number }; night: boolean }) {
  const seeds = useMemo(() => {
    const a = new Float32Array(count*3);
    for (let i=0;i<count;i++) {
      a[i*3] = (skyHash(83+i)-.5)*WATER_COURT.cascade.width*.935;
      a[i*3+1] = .25+.84*skyHash(527+i);
      a[i*3+2] = skyHash(i+4271);
    }
    return a;
  }, []);
  const uniforms = useMemo(() => ({ seconds: time, night: { value: Number(night) } }), [time, night]);
  return <points name="Spillway spray" position={[4,.09,-5.935]} renderOrder={3} raycast={() => {}}>
    <bufferGeometry>
      <bufferAttribute attach="attributes-position" args={[seeds,3]}/>
    </bufferGeometry>
    <shaderMaterial transparent depthWrite={false} uniforms={uniforms}
      vertexShader={splashVertex} fragmentShader={splashFragment}/>
  </points>;
}
