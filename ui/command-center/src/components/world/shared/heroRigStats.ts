/**
 * Measurement only (World Phase 1 S4): the instanced hero rig's own draw census, per pass, written by the rig mount
 * each frame and read by shared/perf (__worldPerf) so the A/B trace can show the call drop from the running app.
 * Counts are the rig's InstancedMeshes (wardrobe meshes are separate and listed apart). `rig` is 'pivot' unless
 * the instanced rig is mounted, in which case the numbers describe it.
 */
export const heroRigStats = { rig: 'pivot' as 'pivot' | 'instanced', mainCalls: 0, shadowCalls: 0, mainTriangles: 0, shadowTriangles: 0, meshes: 0, wardrobeMeshes: 0, wardrobeCasters: 0 };
export function resetHeroRigStats() { Object.assign(heroRigStats, { rig: 'pivot', mainCalls: 0, shadowCalls: 0, mainTriangles: 0, shadowTriangles: 0, meshes: 0, wardrobeMeshes: 0, wardrobeCasters: 0 }); }
