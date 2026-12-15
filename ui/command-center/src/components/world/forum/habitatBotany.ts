import {
  BufferGeometry, Color, DoubleSide, Float32BufferAttribute, InstancedBufferAttribute,
  InstancedMesh, MeshStandardMaterial, Object3D,
} from 'three';

/** Geometry lives in the plant's own frame. Every leaf blade and flower
 * starts at the origin, so it can flex without leaving its stem. */
class BotanicalShape {
  private points: number[] = [];
  private tint: number[] = [];
  private uv: number[] = [];
  private indices: number[] = [];

  vertex(x: number, y: number, z: number, colour: Color, across: number, bend: number) {
    this.points.push(x, y, z);
    this.tint.push(colour.r, colour.g, colour.b);
    this.uv.push(across, bend);
    return this.points.length / 3 - 1;
  }

  triangle(a: number, b: number, c: number) { this.indices.push(a, b, c); }

  /** Stitch a grid from adjacent rows without duplicating seam vertices. */
  quad(a: number, stride: number) {
    this.indices.push(a, a + stride, a + 1, a + 1, a + stride, a + stride + 1);
  }

  finish(name: string) {
    const geometry = new BufferGeometry();
    geometry.name = name;
    geometry.setAttribute('position', new Float32BufferAttribute(this.points, 3));
    geometry.setAttribute('color', new Float32BufferAttribute(this.tint, 3));
    geometry.setAttribute('uv', new Float32BufferAttribute(this.uv, 2));
    geometry.setIndex(this.indices);
    geometry.computeVertexNormals();
    geometry.computeBoundingSphere();
    return geometry;
  }
}

export const LEAF_ROWS = 5;
export function foldedLeaf() {
  const blade = new BotanicalShape();
  const base = blade.vertex(0, 0, 0, new Color(.28, .4, .34), .5, 0);
  for (let i = 1; i < LEAF_ROWS; i++) {
    const t = i / LEAF_ROWS;
    const arc = Math.sin(Math.PI * t);
    const width = .225 * arc * (1.15 - .34 * t);
    const spine = .18 * arc - .13 * t * t;
    const y = .92 * t;
    const row = blade.vertex(-width, y, spine - .08 * arc, new Color(.52 + t * .5, .65 + t * .35, .69), 0, t);
    blade.vertex(.025 * arc, y, spine, new Color(.67 + t * .49, .72 + t * .35, .78), .5, t);
    blade.vertex(width, y, spine - .043 * arc + .042 * Math.sin(8 * t), new Color(.54 + t * .54, .71 + t * .3, .75), 1, t);
    if (i === 1) {
      blade.triangle(base, row, row + 1);
      blade.triangle(base, row + 1, row + 2);
    } else {
      blade.quad(row - 3, 3);
      blade.quad(row - 2, 3);
    }
  }
  const tip = blade.vertex(.045, .94, -.13, new Color(1.36, 1.13, .75), .5, 1);
  blade.triangle(tip - 3, tip, tip - 2);
  blade.triangle(tip - 2, tip, tip - 1);
  return blade.finish('Laurel • folded blade and arched midrib');
}

/** Five overlapping, twisted fans. The lip curls down toward the outer
 * margin, with a raised style and a crown of individual pollen grains. */
export function hibiscus() {
  const bloom = new BotanicalShape();
  const radius = [.035, .28, .61, .85, 1];
  const height = [0, .22, .36, .38, .29];
  const width = [.034, .2, .44, .5, .31];
  const tones = ['#81112e', '#d82741', '#ff624d', '#ff9270', '#ffcf97'].map(c => new Color(c));
  for (let petal = 0; petal < 5; petal++) {
    const a = petal * 2 * Math.PI / 5;
    const c = Math.cos(a), s = Math.sin(a);
    for (let row = 0; row < radius.length; row++) {
      const t = row / 4;
      for (let i = 0; i < 5; i++) {
        const u = i * .5 - 1;
        const r = radius[row] * (1 - u * u * .135 + .042 * Math.sin(3 * petal + 5 * u) * t);
        const x = width[row] * u + .15 * t * t;
        const y = height[row] + t * (.13 * u * u + .085 * u + .042 * Math.sin(9 * u + petal));
        const colour = tones[row].clone().multiplyScalar(.94 + .11 * Math.sin(petal + i * 1.7));
        const v = bloom.vertex(c * x + s * r, y, c * r - s * x, colour, i / 4, t);
        if (row && i) bloom.quad(v - 6, 5);
      }
    }
  }
  const gold = new Color('#ffc338'), saffron = new Color('#ff7421'), honey = new Color('#fff1a4');
  for (let i = 0; i < 6; i++) {
    const a = i * Math.PI / 3, c = Math.cos(a), s = Math.sin(a);
    const root = bloom.vertex(.082 * c, 0, .082 * s, saffron, .5, 0);
    bloom.vertex(.1 + .044 * c, .73, .044 * s, gold, .5, .52);
    const next = (i < 5 ? root + 2 : root - 10);
    bloom.triangle(root, root + 1, next);
    bloom.triangle(next, root + 1, next + 1);
  }
  for (let grain = 0; grain < 9; grain++) {
    const a = 2.4 * grain, y = .49 + grain * .033;
    const x = .13 * y + .056 * Math.cos(a), z = .056 * Math.sin(a);
    const b = bloom.vertex(x, y - .067, z, saffron, .5, .5);
    bloom.vertex(x, y + .067, z, honey, .5, .5);
    for (let i = 0; i < 4; i++) {
      bloom.vertex(x + .064 * Math.cos(i * Math.PI / 2), y, z + .064 * Math.sin(i * Math.PI / 2), gold, .5, .5);
      const k = b + 2 + i, next = b + 2 + (i + 1) % 4;
      bloom.triangle(b, k, next);
      bloom.triangle(b + 1, next, k);
    }
  }
  return bloom.finish('Hibiscus • fluted corolla and golden stamens');
}

export function gardenWeather() {
  const time = { value: 0 }, night = { value: 0 };
  return {
    time, night,
    advance(delta: number, reduced: boolean, moonlit: boolean) {
      night.value = moonlit ? 1 : 0;
      if (!reduced && Number.isFinite(delta) && delta > 0) time.value += Math.min(.05, delta);
    },
  };
}

export function botanicalMaterial(kind: 'leaf' | 'flower', weather: ReturnType<typeof gardenWeather>) {
  const bloom = kind === 'flower';
  const material = new MeshStandardMaterial({
    name: bloom ? 'Coral hibiscus' : 'Jade laurel', side: DoubleSide,
    roughness: bloom ? .71 : .56, vertexColors: true,
  });
  material.customProgramCacheKey = () => 'garden-botany-v1:' + kind;
  material.onBeforeCompile = shader => {
    shader.uniforms.gardenTime = weather.time;
    shader.uniforms.gardenNight = weather.night;
    shader.vertexShader = 'uniform float gardenTime; varying vec3 gardenBlade;\n' + shader.vertexShader
      .replace('#include <beginnormal_vertex>', `#include <beginnormal_vertex>
        vec3 root = instanceMatrix[3].xyz;
        float gust = sin(dot(root, vec3(.71,.14,.37)) - gardenTime * 1.18);
        float flutter = sin(dot(root, vec3(3.85,4.41,-2.27)) + gardenTime * 3.37);
        float bend = ${bloom ? '.074' : '.127'} * uv.y * (gust + .31 * flutter * uv.y);
        mat2 sway = mat2(cos(bend), sin(bend), -sin(bend), cos(bend));
        objectNormal.yz = sway * objectNormal.yz;
        gardenBlade = vec3(uv, gust);`)
      .replace('#include <begin_vertex>', `#include <begin_vertex>
        transformed.yz = sway * transformed.yz;`);
    shader.fragmentShader = 'uniform float gardenNight; varying vec3 gardenBlade;\n' + shader.fragmentShader
      .replace('#include <emissivemap_fragment>', `#include <emissivemap_fragment>
        ${bloom ? `
        totalEmissiveRadiance += diffuseColor.rgb * (.047 + gardenNight * (.39 + .055 * gardenBlade.z));` : `
        float rib = abs(gardenBlade.x - .5);
        float vein = 1. - smoothstep(.006, .017 + fwidth(rib), rib);
        vein *= 1. - smoothstep(.023, .17, fwidth(gardenBlade.x));
        diffuseColor.rgb *= mix(vec3(1.), vec3(1.65,1.33,.91), vein);
        totalEmissiveRadiance += diffuseColor.rgb * vec3(.09,.16,.12) * gardenNight;`}`);
  };
  return material;
}

/** A scratch transform per batch builder, no retained Object3D per blade. */
export class BotanicalBatches {
  private pose = new Object3D();
  private cells = new Map<string, { matrices: number[]; colours: number[] }>();

  add(key: string, x: number, y: number, z: number, length: number, width: number,
    tilt: number, yaw: number, roll: number, tint: Color) {
    let cell = this.cells.get(key);
    if (!cell) {
      cell = { matrices: [], colours: [] };
      this.cells.set(key, cell);
    }
    const pose = this.pose;
    pose.position.set(x, y, z);
    pose.rotation.set(tilt, yaw, roll, 'YXZ');
    pose.scale.set(width, length, length);
    pose.updateMatrix();
    pose.matrix.toArray(cell.matrices, cell.matrices.length);
    cell.colours.push(tint.r, tint.g, tint.b);
  }

  *meshes(geometry: BufferGeometry, material: MeshStandardMaterial) {
    for (const [key, { matrices, colours }] of this.cells) {
      const mesh = new InstancedMesh(geometry, material, colours.length / 3);
      mesh.name = material.name + ' • ' + key;
      mesh.instanceMatrix.array.set(matrices);
      mesh.instanceColor = new InstancedBufferAttribute(new Float32Array(colours), 3);
      mesh.receiveShadow = true;
      mesh.computeBoundingSphere();
      if (mesh.boundingSphere) mesh.boundingSphere.radius += .13;
      yield mesh;
    }
  }
}
