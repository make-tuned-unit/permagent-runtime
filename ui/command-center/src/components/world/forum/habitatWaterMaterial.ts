import { MeshPhysicalMaterial, Vector4 } from 'three';
import { WATER_COURT, impactFoamGlsl } from './habitatWaterFlow';
import type { PoolReflection } from './habitatReflections';

// A long swell carries shorter, crossing capillary waves downstream. Curve
// the fronts around one another, and filter fine detail before it aliases.
const waterFunctions = `
  varying vec3 vWaterWorld;
  uniform float uWaterTime;
  uniform sampler2D uMirror;
  uniform vec4 uMirrorUV;
  uniform float uMirrorWeight;

  vec2 waterSlope(vec2 waveXZ, float t, float detail) {
    vec2 warp = sin(waveXZ.yx * vec2(2.1, 1.3) + vec2(-.72, .49) * t);
    vec2 q = waveXZ + warp * .115;
    vec2 longWave = vec2(.009, .023) * cos(dot(q, vec2(2.05, 5.15)) - t * 1.85)
                  + vec2(-.014, .009) * cos(dot(q, vec2(-6.8, 4.5)) - t * 1.33 + warp.x);
    vec2 shortWave = vec2(.011, .009) * cos(dot(q, vec2(12.6, 10.4)) - t * 2.38 + warp.y)
                   + vec2(-.006, .012) * cos(dot(q, vec2(-9.7, 19.5)) - t * 3.18)
                   + vec2(.003, .006) * cos(dot(q, vec2(14.7, 33.5)) - t * 4.76 + 1.7 * warp.x);
    vec2 strike = waveXZ - vec2(4., ${WATER_COURT.foam.impactZ.toFixed(4)});
    strike.x *= .39;
    float r = length(strike);
    shortWave += .055 * strike / max(.08, r) * cos(r * 23. - t * 5.6 + warp.x) * exp(-1.42 * r);
    return longWave + detail * shortWave;
  }

`;

export function createHabitatWaterMaterial(time: { value: number }, night = false, reflection?: PoolReflection) {
  const material = new MeshPhysicalMaterial({
    color: '#163f3b', roughness: .4, metalness: 0, ior: 1.333,
    transparent: true, opacity: .84, depthWrite: true,
    clearcoat: .06, clearcoatRoughness: .68, specularIntensity: .48, envMapIntensity: .22,
  });
  material.onBeforeCompile = shader => {
    shader.uniforms.uWaterTime = time;
    Object.assign(shader.uniforms, reflection ?? {
      uMirror: { value: null }, uMirrorWeight: { value: 0 }, uMirrorUV: { value: new Vector4() },
    });
    shader.vertexShader = 'varying vec3 vWaterWorld;\n' + shader.vertexShader;
    shader.vertexShader = shader.vertexShader.replace('#include <worldpos_vertex>', `
      #include <worldpos_vertex>
      vWaterWorld = (modelMatrix * vec4(transformed, 1.0)).xyz;
    `);
    shader.fragmentShader = waterFunctions + shader.fragmentShader;
    shader.fragmentShader = shader.fragmentShader.replace('#include <color_fragment>', `
      #include <color_fragment>
      float waterDetail = 1. - smoothstep(.025, .115, length(fwidth(vWaterWorld.xz)));
      vec2 waterGradient = waterSlope(vWaterWorld.xz, uWaterTime, waterDetail);
      vec3 waterNormal = normalize(vec3(-waterGradient.x, 1., -waterGradient.y));
      vec3 incidentWater = normalize(vWaterWorld - cameraPosition);
      float waterFoam;
      {
        vec2 depthXZ = vWaterWorld.xz;
        float depthT = uWaterTime;
        float upperEdge = max(abs(depthXZ.x - 4.) / 1.52, abs(depthXZ.y + 8.05) / 1.61);
        float lowerEdge = max(abs(depthXZ.x - 4.) / 1.88, abs(depthXZ.y + 2.) / 2.97);
        float rillEdge = max(abs(depthXZ.x - 4.) / 1.39, abs(depthXZ.y + 5.51) / .55);
        float depth = smoothstep(0., .68, 1. - min(upperEdge, min(lowerEdge, rillEdge)));

        // Intersect the refracted view with the real bed elevation. This keeps
        // caustics at the bottom as the viewer orbits without a refraction pass.
        float bedY = vWaterWorld.y > .5 ? ${WATER_COURT.beds.upper.topY.toFixed(4)} : ${WATER_COURT.beds.lower.topY.toFixed(4)};
        vec3 through = refract(incidentWater, waterNormal, 1. / 1.333);
        float path = (vWaterWorld.y - bedY) / max(.4, -through.y);
        vec2 bedXZ = depthXZ + through.xz * path;
        vec3 transmission = exp(-vec3(5.4, 2.15, 1.35) * (path + depth * .27));
        diffuseColor.rgb = mix(vec3(.005,.062,.093), vec3(.115,.43,.365), transmission);

        // Local area of two crossing families of refracted rays. Evaluate
        // the Jacobian analytically to avoid 2x2 derivative blocks at folds.
        vec2 field = mat2(7.3, -3.8, 4.2, 9.8) * bedXZ + waterGradient * 9.;
        field += .86 * sin(field.yx * .61 + depthT * vec2(-.65, .8));
        vec2 crossFlow = -.62 * sin(field.yx * 1.13 + field * .52 + depthT * .72);
        vec2 diagonal = 1. + .98 * cos(field - depthT * vec2(.61, 1.2)) + .52 * crossFlow;
        float area = abs(diagonal.x * diagonal.y - 1.2769 * crossFlow.x * crossFlow.y);
        float caustic = (1. - smoothstep(.012, .26, area)) * waterDetail;
        diffuseColor.rgb += caustic * transmission * ${night ? 'vec3(.02,.08,.11)' : 'vec3(.48,.62,.42)'};

        ${impactFoamGlsl('depthT')}
        waterFoam = foam;
        diffuseColor.rgb = mix(diffuseColor.rgb, vec3(.78,.86,.84), foam * ${WATER_COURT.foam.mix.toFixed(4)});
        diffuseColor.a = .67 + .15 * depth + .11 * foam;
      }
    `);
    shader.fragmentShader = shader.fragmentShader.replace('#include <normal_fragment_maps>', `
      #include <normal_fragment_maps>
      normal = normalize(mat3(viewMatrix) * waterNormal);
    `).replace('#include <clearcoat_normal_fragment_maps>', `
      #include <clearcoat_normal_fragment_maps>
      #ifdef USE_CLEARCOAT
        clearcoatNormal = normalize(mat3(viewMatrix) * vec3(-.55 * waterGradient.x, 1., -.55 * waterGradient.y));
      #endif
    `);
    shader.fragmentShader = shader.fragmentShader.replace('#include <opaque_fragment>', `
      {
        vec3 skyRay = reflect(incidentWater, waterNormal);
        float horizon = smoothstep(.08, .42, skyRay.y);
        vec3 sky = ${night ? 'mix(vec3(.015,.06,.11),vec3(.06,.32,.48),horizon)'
                           : 'mix(vec3(.16,.42,.39),vec3(.48,.78,.96),horizon)'};
        // Intersect a perturbed reflected ray with the cached mirror at a
        // short effective range. Keep displacements within the capture skirt.
        vec2 distortion = clamp((skyRay.xz - incidentWater.xz) * 1.5 +
          (skyRay.y + incidentWater.y) * incidentWater.xz * 1.7, vec2(-.29), vec2(.29));
        vec2 mirrorUV = (vWaterWorld.xz + distortion - uMirrorUV.xy) * uMirrorUV.zw;
        vec3 reflected = mix(sky, texture2D(uMirror, mirrorUV).rgb, uMirrorWeight);
        float cosine = clamp(dot(-incidentWater, waterNormal), 0., 1.);
        float fresnel = .0204 + .9796 * pow(1. - cosine, 5.);
        float weight = (.055 + .88 * fresnel) * (1. - waterFoam * .75);
        outgoingLight = mix(outgoingLight, reflected, weight);
        diffuseColor.a = mix(diffuseColor.a, .99, weight);
        #if NUM_DIR_LIGHTS > 0
          float sun = max(0., dot(mat3(viewMatrix) * skyRay, directionalLights[0].direction));
          outgoingLight += directionalLights[0].color * .45 * pow(sun, 750.) * waterDetail;
        #endif
      }
      #include <opaque_fragment>
    `);
  };
  material.customProgramCacheKey = () => `habitat-water-flow-v6-${night}`;
  return material;
}
