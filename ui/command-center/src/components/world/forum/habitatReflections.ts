import {
  Box3, Frustum, HalfFloatType, Matrix4, PerspectiveCamera, UnsignedByteType, Vector3, Vector4, WebGLRenderTarget,
  type Camera, type Object3D, type Scene, type Texture, type WebGLRenderer,
} from 'three';
import { WATER_COURT } from './habitatWaterFlow';

export interface PoolReflection {
  uMirror: { value: Texture | null };
  uMirrorUV: { value: Vector4 };
  uMirrorWeight: { value: number };
}

type Basin = typeof WATER_COURT.lower | typeof WATER_COURT.upper | typeof WATER_COURT.rill;

function pool(width: number, height: number, ...basins: Basin[]) {
  const box = new Box3();
  for (const { center: [x, y, z], sizeXZ: [w, h] } of basins) {
    box.expandByPoint(new Vector3(x - w / 2, y, z - h / 2));
    box.expandByPoint(new Vector3(x + w / 2, y, z + h / 2));
  }
  // Leave a skirt outside the coping for the displacement of reflected rays.
  const margin = .32;
  const x = box.min.x - margin, z = box.min.z - margin;
  const w = box.max.x + margin - x, h = box.max.z + margin - z;
  const uniforms: PoolReflection = {
    uMirror: { value: null },
    uMirrorUV: { value: new Vector4(x, z, 1 / w, 1 / h) },
    uMirrorWeight: { value: 0 },
  };
  const target = new WebGLRenderTarget(width, height, { samples: 0, type: HalfFloatType });
  target.texture.name = 'Garden reflection';
  return { box, uniforms, target, capturedFrom: new Vector3() };
}

/** An off-axis frustum from the mirrored eye. Looking straight up with +Z as
 * camera up makes world XZ map directly to UV. The pool itself is the near
 * plane, clipping submerged geometry and culling the rest of the garden.
 * Turning in place doesn't change the reflection at any surface point. */
export function aimPoolCamera(camera: PerspectiveCamera, eye: Vector3, level: number, uv: Vector4) {
  const near = eye.y - level;
  if (near <= .025) return false;
  camera.position.set(eye.x, level - near, eye.z);
  camera.rotation.set(Math.PI / 2, 0, 0);
  camera.near = near;
  camera.far = 6000;
  const left = uv.x - eye.x, bottom = uv.y - eye.z;
  camera.projectionMatrix.makePerspective(left, left + 1 / uv.z, bottom + 1 / uv.w, bottom, near, camera.far);
  camera.projectionMatrixInverse.copy(camera.projectionMatrix).invert();
  camera.updateMatrixWorld();
  return true;
}

function capture(gl: WebGLRenderer, scene: Scene, camera: PerspectiveCamera, surfaces: Object3D, target: WebGLRenderTarget) {
  const previous = gl.getRenderTarget(), face = gl.getActiveCubeFace(), mip = gl.getActiveMipmapLevel();
  const { autoUpdate, needsUpdate } = gl.shadowMap;
  const clear = gl.autoClear, visible = surfaces.visible, xr = gl.xr.enabled;
  try {
    // Exclude both levels to prevent feedback. The falling sheet stays visible.
    surfaces.visible = false;
    gl.xr.enabled = false;
    gl.shadowMap.autoUpdate = gl.shadowMap.needsUpdate = false;
    gl.autoClear = true;
    gl.setRenderTarget(target);
    gl.state.buffers.depth.setMask(true);
    gl.render(scene, camera);
  } finally {
    gl.autoClear = clear;
    gl.shadowMap.autoUpdate = autoUpdate;
    gl.shadowMap.needsUpdate = needsUpdate;
    gl.xr.enabled = xr;
    surfaces.visible = visible;
    gl.setRenderTarget(previous, face, mip);
  }
}

export function createGardenReflections() {
  const lower = pool(224, 384, WATER_COURT.lower, WATER_COURT.rill);
  const upper = pool(192, 192, WATER_COURT.upper);
  const levels = [lower, upper];
  const mirror = new PerspectiveCamera(), eye = new Vector3();
  const frustum = new Frustum(), clip = new Matrix4();
  let elapsed = 0, next = 0;

  // Called before the main render/composer, never from a render callback.
  // Time-slice the two levels, sharing one pass between the bridge and rill.
  function update(gl: WebGLRenderer, scene: Scene, camera: Camera, surfaces: Object3D, dt: number) {
    if (!surfaces.visible || gl.xr.isPresenting || !Number.isFinite(dt)) return;
    camera.updateWorldMatrix(true, false);
    eye.setFromMatrixPosition(camera.matrixWorld);
    // A teleport or a snap to a workstation invalidates the previous eye.
    for (const level of levels) {
      if (level.capturedFrom.distanceToSquared(eye) > 2.25) level.uniforms.uMirrorWeight.value = 0;
    }
    elapsed += Math.max(0, dt);
    // Leave more room for the main pass on already-constrained frames.
    if (elapsed < (dt > .04 ? .25 : 1 / 12)) return;
    elapsed = 0;
    frustum.setFromProjectionMatrix(clip.multiplyMatrices(camera.projectionMatrix, camera.matrixWorldInverse));
    for (let i = 0; i < levels.length; i++) {
      const index = (next + i) % levels.length;
      const { box, target, uniforms } = levels[index];
      const distance = box.distanceToPoint(eye);
      if (distance >= 32 || !frustum.intersectsBox(box)
        || !aimPoolCamera(mirror, eye, box.min.y, uniforms.uMirrorUV.value)) {
        uniforms.uMirrorWeight.value = 0;
        continue;
      }
      if (!uniforms.uMirror.value && !gl.extensions.has('EXT_color_buffer_float')) {
        target.texture.type = UnsignedByteType;
      }
      capture(gl, scene, mirror, surfaces, target);
      levels[index].capturedFrom.copy(eye);
      uniforms.uMirror.value = target.texture;
      uniforms.uMirrorWeight.value = Math.min(1, (32 - distance) / 10);
      next = 1 - index;
      break;
    }
  }

  return {
    lower: lower.uniforms, upper: upper.uniforms, update,
    dispose() { levels.forEach(level => level.target.dispose()); },
  };
}
