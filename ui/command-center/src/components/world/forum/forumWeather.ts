/** The campus dome and lagoon share the same wind, sun and atmosphere.
 * Three binds these objects by reference, including after a program change. */
export const forumWeather = {
  forumTime: { value: 0 },
  forumNight: { value: 0 },
};

export const FORUM_WEATHER_GLSL = /* glsl */ `
uniform float forumTime;
uniform float forumNight;

// Continuous across the dome seam. Projecting a viewing ray onto a high
// layer makes the clouds recede naturally toward the horizon in any camera.
float forumCloudNoise(vec2 p) {
  vec2 i = floor(p), f = fract(p);
  f = f * f * (3.0 - 2.0 * f);
  vec4 h = fract((i.x + vec4(0., 1., 0., 1.)) * .1031
               + (i.y + vec4(0., 0., 1., 1.)) * .11369);
  h *= h + 33.33;
  h = fract(h * (2.0 * h + 17.0));
  return mix(mix(h.x, h.y, f.x), mix(h.z, h.w, f.x), f.y);
}

vec3 forumAtmosphere(vec3 ray) {
  float height = max(ray.y, 0.0);
  float haze = 1.0 - smoothstep(0.0, .34, height);
  vec2 wind = vec2(.029, .008) * forumTime;
  vec2 p = ray.xz * (1.85 / (.14 + height)) - wind;
  mat2 shear = mat2(1.64, 1.21, -1.21, 1.64);
  float mass = forumCloudNoise(p);
  vec2 q = shear * p + 4.2;
  float billow = forumCloudNoise(q - wind * .24);
  float density = .56 * mass + .27 * billow;
  #ifdef FORUM_DOME
    q = shear * q + 2.4;
    density += .115 * forumCloudNoise(q + wind * .55)
             + .055 * forumCloudNoise(shear * q + 8.7);
  #else
    // Ripples blur the small billows in reflection.
    density += .085;
  #endif
  float clouds = smoothstep(.50, .75, density) * smoothstep(.012, .15, height);
  if (forumNight > .5) {
    vec3 dusk = vec3(.003, .007, .023) + vec3(.031, .048, .084) * haze;
    // Fold the lower edge of the light curtain. Soft vertical rays fade
    // into the stars, with shorter emerald strands under a violet canopy.
    float t = forumTime * .095;
    float arc = dot(ray.xz, vec2(.93, .37));
    float fold = sin(8.0 * arc + t + .6 * sin(14.0 * arc - t));
    float y = height - .23 - .052 * fold - .011 * sin(32.0 * arc + t);
    float veil = smoothstep(-.042, .012, y) * exp(-max(y, 0.0) * 9.0);
    float rays = forumCloudNoise(vec2(arc * 74.0 + 2.5 * fold, t));
    float north = smoothstep(-.25, .89, -ray.z);
    dusk += north * veil * (.42 + .58 * rays)
          * mix(vec3(.026, .23, .166), vec3(.114, .062, .235), smoothstep(.02, .18, y));
    return mix(dusk, vec3(.029, .048, .088) + .04 * billow, clouds * .64);
  }

  vec3 sun = normalize(vec3(-.95, .27, -.16));
  float alignment = max(dot(ray, sun), 0.);
  float glow = pow(alignment, 7.);
  vec3 clearSky = mix(vec3(1.0, .739, .51), vec3(.024, .132, .36), pow(height, .38));
  clearSky += vec3(.84, .5, .19) * glow + vec3(2.0, 1.26, .57) * pow(alignment, 230.);
  float edge = 1.0 - smoothstep(.55, .75, density);
  vec3 cloud = mix(vec3(.38, .45, .615), vec3(1.1, .95, .82),
                   clamp(billow * .72 + edge * .56, 0., 1.));
  cloud += vec3(1.4, .82, .39) * glow * (.36 + edge);
  return mix(clearSky, cloud, clouds * .91);
}
`;
