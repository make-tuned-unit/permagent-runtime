// All shading is in the gate's rigid local frame. The same horizon and
// moonlight appear on the wet stone and on the water outside the colonnade.
export const sanctuaryVertex = `
uniform float seconds;
varying vec3 local, eye;
varying vec2 surface;
void main(){
  local = position;
  surface = uv;
  if (uv.x >= 10. && uv.x <= 11.) {
    // The top seam stays on the lintel. Folds travel at two wind speeds.
    float v = uv.y;
    float phase = position.x*.48 + position.z*.72 + seconds*1.08 - v*4.;
    local.xz += v*v*vec2(.16*sin(phase),.21*cos(phase+.8*uv.x));
    local.y += v*.042*sin(phase*2.+uv.x*5.);
  } else if (uv.x > 5.5 && uv.x < 7.5) {
    local.xz += vec2(.04,.033)*sin(seconds*1.09+position.z+position.y*.94);
  }
  vec4 view = modelViewMatrix * vec4(local,1.);
  eye = -view.xyz * mat3(modelViewMatrix);
  gl_Position = projectionMatrix * view;
}`;

const common = `
varying vec3 local, eye;
varying vec2 surface;
uniform float seconds;
float hash(vec2 p) {
  vec3 a = fract(vec3(p.xyx)*vec3(.1031,.103,.0973));
  a += dot(a,a.yzx+33.33);
  return fract((a.x+a.y)*a.z);
}
float noise(vec2 p) {
  vec2 i = floor(p), f = fract(p);
  f = f*f*(3.-2.*f);
  return mix(mix(hash(i),hash(i+vec2(1.,0.)),f.x),
             mix(hash(i+vec2(0.,1.)),hash(i+1.),f.x),f.y);
}
vec3 horizon(vec3 d) {
  vec3 glow = mix(vec3(.18,.25,.54),vec3(.53,.23,.21),smoothstep(-.3,.8,d.x));
  return mix(vec3(.005,.009,.049),glow,exp(-abs(d.y)*7.6));
}
`;

export const sanctuarySky = common + `
void main(){
  vec3 d = -normalize(eye);
  float t = seconds*.016;
  vec3 color = horizon(d);
  if (d.y > 0.) {
    // Sheared curtains drift above the domeless gallery.
    vec2 q = d.xz / (.19+d.y);
    float cloud = noise(q*.67+t)*.58 + noise(q*1.31-t)*.3 + noise(q*3.2)*.12;
    float fold = d.y-.29-.16*sin(d.x*4.1+cloud*5.+t);
    float aurora = exp(-abs(fold)*13.) * smoothstep(.08,.35,d.y);
    color += vec3(.025,.32,.42)*aurora*(.45+.7*cloud);
    color += vec3(.095,.046,.18)*smoothstep(.42,.74,cloud);
    float stream = noise(d.xz*5.2 + vec2(t*2.,-t))-.5;
    float ribbon = d.y-.17-.13*stream-.067*sin(4.7*d.x+2.6*d.z+t*5.);
    color += vec3(.018,.19,.14)*exp(-abs(ribbon)*19.) * (.27+.73*noise(q*2.-t));
    vec2 s = q*53.;
    float star = hash(floor(s));
    float sparkle = 1.-smoothstep(.015,.14,length(fract(s)-.5));
    color += vec3(.93,.89,1.5)*sparkle*step(.81,star)*(.6+.4*star)*smoothstep(.06,.39,d.y);
    vec3 lunar = normalize(vec3(.724,.121,1.));
    float disc = distance(d,lunar);
    color += vec3(.31,.39,.81)*exp(-13.*disc);
    if (disc < .049) {
      vec3 side = normalize(cross(lunar,vec3(0.,1.,0.)));
      vec2 uv = vec2(dot(d,side),dot(d,cross(side,lunar)))/.047;
      vec3 normal = vec3(uv,sqrt(max(0.,1.-dot(uv,uv))));
      float phase = smoothstep(-.12,.54,dot(normal,vec3(-.88,.37,.28)));
      float seas = .52+.36*noise(uv*4.)+.22*noise(uv*13.);
      vec3 face = mix(vec3(.13,.15,.32),vec3(1.55,1.32,1.16)*seas,phase);
      color = mix(color,face,1.-smoothstep(.046,.048,disc));
    }
  } else {
    vec3 origin = eye+local;
    vec2 p = origin.xz - (origin.y+.56)*d.xz/min(-.0001,d.y);
    float detail = 1.-smoothstep(.26,3.5,length(fwidth(p)));
    float waves = mix(noise(p*vec2(.21,1.5)+t*5.),noise(p*vec2(.72,4.)+t*9.),detail)-.5;
    color = mix(color,vec3(.009,.032,.089)+vec3(.06,.16,.28)*waves,smoothstep(0.,.26,-d.y));
    color += vec3(.29,.44,.75)*pow(max(0.,dot(d,normalize(vec3(.724,-.121,1.)))),47.)*(waves+.5);
  }
  gl_FragColor = vec4(color,1.);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;

export const sanctuaryStone = common + `
float line(float x, float w, float aa) {
  return 1.-smoothstep(w,w+aa,abs(x));
}
vec3 paving(vec2 p, vec3 view, float grain) {
  float aa = clamp(length(fwidth(p))*.58,.002,.065);
  vec2 tile = p*vec2(.82,.64);
  vec2 edge = abs(fract(tile)-.5);
  float mortar = smoothstep(.492-aa,.5,max(edge.x,edge.y));
  vec3 slate = mix(vec3(.025,.046,.094),vec3(.098,.16,.23),hash(floor(tile))*.36+.41*grain);
  slate *= 1.-.63*mortar;
  vec2 q = p-vec2(0.,-7.5);
  float r = length(q), a = atan(q.y,q.x);
  float band = max(line(r-3.75,.03,aa),line(r-4.18,.018,aa));
  float facets = abs(cos(a*16.));
  float ticks = smoothstep(.953,1.,facets)*line(r-3.96,.16,aa);
  float petal = line(r-2.73-.76*cos(8.*a),.015,aa);
  petal = max(petal,line(r-2.73+.76*cos(8.*a),.015,aa));
  float axis = max(line(abs(p.x)-4.82,.019,aa),line(abs(p.x)-5.02,.034,aa));
  float ring = max(line(length(p)-4.3,.032,aa),line(length(p)-4.54,.017,aa));
  float inlay = max(max(band,ticks),max(max(axis,ring),petal));
  // Beyond the double brass border the dark polished stone catches the arcade.
  vec3 reflected = reflect(-view,vec3(0.,1.,0.));
  float hit = (12.-sign(reflected.x)*p.x)/max(abs(reflected.x),.001);
  float row = (p.y+reflected.z*hit+21.)/6.45;
  float arch = abs(fract(row)-.5)*2.;
  float top = 7.15+4.4*sqrt(max(0.,1.-arch*arch));
  vec3 mirror = horizon(reflected);
  mirror *= 1.-.71*smoothstep(.76,.94,arch);
  mirror += vec3(.84,.33,.098)*exp(-27.*(1.-arch))*smoothstep(0.,3.,top-hit*reflected.y);
  float grazing = pow(1.-clamp(view.y,0.,1.),2.);
  slate += mirror * grazing * (.36+.39*smoothstep(5.,5.2,abs(p.x)));
  slate += vec3(.18,.07,.021)*exp(-abs(abs(p.x)-10.)*.91);
  slate += vec3(.048,.11,.145)*exp(-.42*abs(length(p)-3.8));
  float contact = smoothstep(3.71,4.28,length(p));
  return mix(slate,vec3(.76,.39,.112)*(.47+grain),inlay)*(.42+.58*contact);
}
void main() {
  vec3 n = normalize(cross(dFdx(local),dFdy(local)));
  vec3 view = normalize(eye);
  vec2 q = local.xz + local.y*vec2(.48,1.);
  float veins = noise(q*.72+noise(q*.42)*2.6+.18*noise(q*6.));
  float grain = .65*veins+.26*noise(q*4.)+.09*noise(q*69.);
  vec3 color;
  if (surface.x > 12.) {
    if (local.y < -.56) discard;
    color = vec3(.029,.056,.123)*(.62+.72*grain+.22*n.y);
    color += vec3(.08,.098,.12)*exp(-max(0.,local.y)*.74);
    if (surface.x > 13.5) color = vec3(1.8,.83,.21);
  } else if (surface.x > 9.) {
    vec2 fabric = vec2(surface.x-10.,surface.y);
    vec2 uv = (fabric - vec2(.5,.68))*vec2(1.,3.08);
    float r = length(uv);
    float trim = min(fabric.x,1.-fabric.x);
    float aa = clamp(length(fwidth(uv))*.62,.005,.044);
    float border = max(line(trim-.066,.013,aa),line(trim-.11,.002,aa));
    float hem = line(fabric.y-.952,.004,aa*.32);
    float emblem = max(line(r-.257,.007,aa),line(r-.198,.002,aa));
    float star = abs(uv.x)*.93 + abs(uv.y)*.66;
    emblem = max(emblem,1.-smoothstep(.086,.09+aa,star));
    emblem = max(emblem,line(uv.x,.003,aa)*smoothstep(.28,.38,r)*smoothstep(.31,.42,1.-fabric.y));
    float folds = .5+.42*cos(fabric.x*16.34+fabric.y*.83)+.16*abs(n.y);
    vec3 velvet = mix(vec3(.004,.018,.066),vec3(.014,.19,.206),folds);
    color = mix(velvet,vec3(1.06,.62,.226)*(.57+.43*folds),max(max(border,hem),emblem));
  } else if (surface.x > 5.5) {
    float edges = pow(1.-max(0.,dot(n,view)),3.);
    float keyed = max(0.,dot(n,normalize(vec3(.55,.72,-.3))));
    color = mix(vec3(.004,.035,.043),vec3(.076,.34,.208),keyed*surface.y);
    color += vec3(.086,.123,.04)*edges;
    if (surface.x > 6.5) color = vec3(1.39,.37,.051)*(.36+.64*keyed);
  } else if (surface.x > 3.5 && surface.x < 4.5) {
    color = paving(local.xz,view,grain);
  } else if (surface.x > 2.5 && surface.x < 3.5) {
    color = vec3(4.,1.64,.46);
  } else {
    vec3 key = normalize(vec3(.45,.62,.75));
    float direct = max(0.,dot(n,key));
    vec3 light = vec3(.22,.31,.54)*(.91+n.y*.41)+vec3(.61,.76,1.2)*direct;
    light += vec3(1.26,.51,.11)*max(0.,dot(n,normalize(vec3(-.74,.4,-.6))));
    vec3 base = surface.x < .5 || surface.x > 4.5 ? vec3(.095,.16,.28) : vec3(.46,.5,.56);
    float nearLamp = max(0.,1.-abs(local.y-4.5)*.26);
    color = base*light*(.46+.72*grain)*surface.y;
    color += vec3(.23,.08,.017)*nearLamp;
    if (abs(surface.x-2.)<.5) {
      float gleam = pow(max(0.,dot(n,normalize(view+key))),18.);
      color = vec3(1.1,.55,.15)*(.33+.46*grain+direct*.81+gleam*2.8);
    }
    color *= .51+.49*smoothstep(0.,1.5,local.y);
  }
  gl_FragColor = vec4(mix(color,vec3(.067,.12,.22),smoothstep(10.,60.,length(eye))*.64),1.);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;

export const sanctuaryLightVertex = `
uniform float seconds, pixels;
varying vec2 light;
void main() {
  vec3 p = position;
  float phase = uv.y*133. + seconds*(.26+.31*uv.y);
  if (uv.x > .5) p += vec3(.5*sin(phase),.31*cos(phase*.7),.26*sin(phase*.84));
  vec4 view = modelViewMatrix*vec4(p,1.);
  gl_Position = projectionMatrix*view;
  float radius = uv.x < .5 ? 2.23 : .029 + .05*uv.y;
  gl_PointSize = clamp(radius*pixels*projectionMatrix[1][1]/max(.3,-view.z),1.,164.);
  light = vec2(uv.x, (.64+.35*cos(phase)) * smoothstep(1.1,3.4,-view.z));
}`;

export const sanctuaryLightFragment = `
varying vec2 light;
void main() {
  float r = length(gl_PointCoord*2.-1.);
  float falloff = 1.-smoothstep(0.,1.,r);
  float alpha = light.x<.5 ? .34*falloff*exp(-3.1*r)
    : light.y*(.26*falloff + .7*exp(-33.*r*r));
  gl_FragColor = vec4(vec3(1.,.56,.17),alpha);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;
