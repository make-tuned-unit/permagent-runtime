import { Suspense, useEffect, useMemo, useState } from 'react';
import { useForumTexture as useTexture } from './useForumTexture';
import { BackSide, Color, DoubleSide, Vector3 } from 'three';
import { createCelestialBodies, SKY_RENDER_ORDER } from './ForumSky';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import { buildHeadlands, daylight, dayFragment, HABITAT_SUN_DIR, headlandFragment, headlandVertex } from './habitatVista';

const celestialNoise = `
float hash(vec3 p){return fract(sin(dot(p,vec3(127.1,311.7,74.7)))*43758.5453);}
float noise(vec3 p){vec3 i=floor(p),f=fract(p);f=f*f*(3.-2.*f);return mix(mix(mix(hash(i),hash(i+vec3(1,0,0)),f.x),mix(hash(i+vec3(0,1,0)),hash(i+vec3(1,1,0)),f.x),f.y),mix(mix(hash(i+vec3(0,0,1)),hash(i+vec3(1,0,1)),f.x),mix(hash(i+vec3(0,1,1)),hash(i+vec3(1,1,1)),f.x),f.y),f.z);}
float cloud(vec3 p){return noise(p)*.57+noise(p*2.03+7.1)*.28+noise(p*4.11+13.2)*.15;}
`;
const planetFragment = `
uniform float day;
${daylight}
uniform vec3 uLight; varying vec3 vLocal; varying vec3 vWorld;
${celestialNoise}
void main(){
  vec3 n=normalize(vLocal),q=n*vec3(7.,13.,7.);
  float curl=cloud(n*6.);float fine=cloud(q*3.+curl*3.);
  float belt=sin(n.y*48.+curl*8.+fine*2.)*.5+.5;
  float weather=cloud(q+vec3(curl*2.,fine,0.));
  vec3 base=mix(vec3(.14,.075,.045),vec3(.48,.31,.19),smoothstep(.18,.82,weather*.62+belt*.38));
  base=mix(base,vec3(.11,.17,.21),smoothstep(.59,.78,weather)*.5);
  base*=.78+fine*.4;
  float light=max(dot(n,normalize(uLight)),0.);vec3 view=normalize(cameraPosition-vWorld);
  float facing=max(dot(n,view),0.),rim=pow(1.-facing,5.);
  vec3 color=base*(.025+1.10*pow(light,.8))+vec3(.009,.023,.069)*(1.-light);
  color+=vec3(.93,.48,.21)*rim*pow(light,.45)*.62 + vec3(.12,.32,.58)*rim*.25;
  if(day > .5){
    vec3 sky = atmosphere(-view,uLight);
    color = sky * (.76 + .16*rim) + (base + vec3(.18,.12,.07))*pow(light,.63) + rim*vec3(.12,.16,.17);
  }
  gl_FragColor=vec4(color,1.);
  #include <colorspace_fragment>
}`;

const moonFragment = `
uniform vec3 uLight; varying vec3 vLocal; varying vec3 vWorld;
${celestialNoise}
void main(){
  vec3 n=normalize(vLocal);float maria=cloud(n*12.);
  vec3 base=mix(vec3(.12,.105,.095),vec3(.32,.29,.25),smoothstep(.24,.73,maria));
  float light=max(dot(n,normalize(uLight)),0.);
  gl_FragColor=vec4(base*(.04+.95*sqrt(light))+vec3(.004,.009,.016),1.);
}`;

function ProceduralDaySky() {
  return <mesh renderOrder={SKY_RENDER_ORDER.dome}>
    <sphereGeometry args={[4480, 48, 32]}/>
    <shaderMaterial side={BackSide} depthWrite={false} toneMapped={false} uniforms={{ sun: { value: HABITAT_SUN_DIR } }}
      vertexShader={`varying vec3 direction;void main(){direction=position;gl_Position=projectionMatrix*viewMatrix*vec4(position+cameraPosition,1.);}`}
      fragmentShader={dayFragment}/>
  </mesh>;
}

function Headlands({ night }: { night: boolean }) {
  const geometry = useMemo(buildHeadlands, []);
  useEffect(() => () => geometry.dispose(), [geometry]);
  return <mesh name="The outer sound" geometry={geometry} raycast={() => {}}>
    <shaderMaterial side={DoubleSide} toneMapped={false} uniforms={{ sun: { value: HABITAT_SUN_DIR }, night: { value: Number(night) } }}
      vertexShader={headlandVertex} fragmentShader={headlandFragment}/>
  </mesh>;
}

function GaiaSurveyFallback() {
  return <mesh renderOrder={SKY_RENDER_ORDER.dome}>
    <sphereGeometry args={[4480, 32, 16]}/>
    <meshBasicMaterial color="#010208" side={BackSide} depthWrite={false} toneMapped={false} fog={false}/>
  </mesh>;
}

/** A continuous lower hemisphere, including the steep downward overview rays.
 * Keep the authored sky above it; no silhouettes, cards or implied destinations.
 * Static in both motion modes and driven only by the applied lighting state. */
export const HABITAT_ATMOSPHERE_RADIUS = 4300;
export const HABITAT_ATMOSPHERE = {
  day: { horizon: '#c7bdb0', lower: '#8295a3' },
  night: { horizon: '#304354', lower: '#182638' },
} as const;
export const habitatAtmosphereFragment = `
uniform vec3 uHorizon; uniform vec3 uLower;
varying vec3 direction;
void main(){
  float y=normalize(direction).y;
  vec3 color=mix(uLower,uHorizon,smoothstep(-1.,.08,y));
  float coverage=1.-smoothstep(-.22,.12,y);
  gl_FragColor=vec4(color,coverage);
  #include <colorspace_fragment>
}`;

export function HabitatAtmosphere({ appearance }: { appearance: 'day' | 'night' }) {
  const uniforms = useMemo(() => ({
    uHorizon: { value: new Color(HABITAT_ATMOSPHERE[appearance].horizon) },
    uLower: { value: new Color(HABITAT_ATMOSPHERE[appearance].lower) },
  }), [appearance]);
  return <mesh renderOrder={SKY_RENDER_ORDER.dome + 1}>
    <sphereGeometry args={[HABITAT_ATMOSPHERE_RADIUS, 48, 32]}/>
    <shaderMaterial side={BackSide} transparent depthWrite={false} toneMapped={false} fog={false} uniforms={uniforms}
      vertexShader={`varying vec3 direction;void main(){direction=position;gl_Position=projectionMatrix*modelViewMatrix*vec4(position,1.);}`}
      fragmentShader={habitatAtmosphereFragment}/>
  </mesh>;
}

function GaiaSurveyBackdrop({ appearance }: { appearance: 'day' | 'night' }) {
  const map = useTexture(`${import.meta.env.BASE_URL}world/astronomy/gaia-edr3-milky-way.webp`);
  const strength = appearance === 'night' ? .085 : .09;
  const tint = useMemo(() => new Color(strength * .58, strength * .87, strength * 1.75), [strength]);
  return <mesh renderOrder={SKY_RENDER_ORDER.dome} rotation={[.22, 1.98, .18]}>
    <sphereGeometry args={[4480, 64, 32]}/>
    <meshBasicMaterial map={map} color={tint} onBeforeCompile={shader => {
      shader.fragmentShader = shader.fragmentShader.replace('#include <map_fragment>', `
        #ifdef USE_MAP
          vec4 sampledDiffuseColor = texture2D(map, vMapUv, 1.8);
          diffuseColor *= sampledDiffuseColor;
          diffuseColor.rgb += vec3(.001,.004,.023);
        #endif
      `);
    }} customProgramCacheKey={() => 'gaia-survey-filter-v2'} side={BackSide} depthWrite={false} toneMapped={false} fog={false}/>
  </mesh>;
}

const ringVertex = `
varying vec3 offset;
void main() {
  offset = mat3(modelMatrix) * position;
  gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.);
}`;
const ringFragment = `
varying vec3 offset;
uniform vec3 sun;
uniform float day;
void main() {
  float r = length(offset) / 196.;
  float phase = (r - 1.18) / .84;
  float shadow = smoothstep(.91, 1.02, length(cross(offset, sun)) / 196.);
  float light = mix(.11, 1., max(step(0., dot(offset, sun)), shadow));
  float lines = .56 + .19 * sin(phase * 39.) + .11 * sin(phase * 81.) + .08 * cos(phase * 155.);
  float gap = smoothstep(.011, .023, abs(phase - .63));
  float dust = smoothstep(0., .16, phase) * (1. - smoothstep(.79, 1., phase)) * lines * gap;
  vec3 color = mix(vec3(.19,.29,.42), vec3(.96,.69,.38), light);
  color = mix(color,vec3(1.,.89,.68),day*.75);
  gl_FragColor = vec4(color, dust * (.73 - .21*day));
  #include <colorspace_fragment>
}`;

function HabitatCelestialBodies({ day }: { day: boolean }) {
  const bodies = useMemo(() => {
    const b = createCelestialBodies();
    b.gasGiant.position.set(-42, 323, -1050);
    b.gasGiant.scale.setScalar(1.75);
    b.gasGiant.material.fragmentShader = planetFragment;
    b.gasGiant.material.uniforms.day = { value: Number(day) };
    b.gasGiant.material.uniforms.uLight.value = HABITAT_SUN_DIR.clone();
    b.moon.position.set(-420, 430, -1200);
    b.moon.material.fragmentShader = moonFragment;
    b.moon.material.uniforms.uLight.value = new Vector3(-.8, .3, .25).normalize();
    return b;
  }, [day]);
  useEffect(() => () => Object.values(bodies).forEach(b => { b.geometry.dispose(); b.material.dispose(); }), [bodies]);
  return <>
    <primitive object={bodies.gasGiant} dispose={null}/>
    <mesh name="Inclined ice rings" position={bodies.gasGiant.position} rotation={[1.49, 0, -.22, 'ZXY']} renderOrder={SKY_RENDER_ORDER.stars - 1}>
      <ringGeometry args={[196 * 1.18, 196 * 2.02, 144]}/>
      <shaderMaterial side={DoubleSide} transparent depthWrite={false} forceSinglePass toneMapped={false}
        uniforms={{ sun: { value: HABITAT_SUN_DIR }, day: { value: Number(day) } }} vertexShader={ringVertex} fragmentShader={ringFragment}/>
    </mesh>
    {!day && <primitive object={bodies.moon} dispose={null}/>}
  </>;
}

export function HabitatSky({ appearance }: { appearance: 'day' | 'night' }) {
  const nightFallback = <GaiaSurveyFallback/>;
  const [seen, setSeen] = useState({ day: appearance === 'day', night: appearance === 'night' });
  useEffect(() => { setSeen(previous => previous[appearance] ? previous : { ...previous, [appearance]: true }); }, [appearance]);
  return <>
    <HabitatAtmosphere appearance={appearance}/>
    {(seen.day || appearance === 'day') && <group visible={appearance === 'day'}>
      <ProceduralDaySky/>
    </group>}
    {(seen.night || appearance === 'night') && <group visible={appearance === 'night'}><GardenAssetBoundary onFailure={() => {}} fallback={nightFallback}>
      <Suspense fallback={nightFallback}><GaiaSurveyBackdrop appearance="night"/></Suspense>
    </GardenAssetBoundary></group>}
    <HabitatCelestialBodies day={appearance === 'day'}/>
    <Headlands night={appearance === 'night'}/>
  </>;
}
