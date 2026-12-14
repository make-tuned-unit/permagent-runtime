#!/usr/bin/env python3
"""Topology-aware N-device placement planner for verified Permagent Mesh groups.

Given a model specification (total layers, weight bytes, hidden size, KV bytes per
layer per token) and a live roster of verified, compute-eligible, opted-in devices
with their usable memory, relative compute speed, and measured link RTT, this
planner computes:

1. Whether the model fits on the group without exceeding any device's safe Metal/RAM
   budget (leaving OS/desktop headroom intact).
2. The fastest execution topology as users join:
   - Uses the minimum number of fastest, lowest-RTT devices required to fit one
     full pipeline (avoiding unnecessary extra serial network hops that slow down
     single-stream latency).
   - Allocates contiguous layer ranges asymmetrically in proportion to each
     device's compute speed (clamped by each device's memory ceiling) so faster
     chips (e.g. M4) carry more layers than slower chips (e.g. M1).
   - Forms additional horizontal pipeline replicas when enough extra devices join
     the verified group, scaling concurrent group throughput linearly while
     keeping per-stream latency minimal.
3. Adaptive wire & speculation policy:
   - Low-RTT wired/Thunderbolt links (< 2 ms): raw BF16 activations, optional light
     speculation (K=4).
   - Higher-RTT Wi-Fi/WAN links (>= 2 ms): int8 per-token wire compression +
     multi-token speculative verification (K=6..8) to amortize network RTT.
"""
from __future__ import annotations

from dataclasses import asdict, dataclass
import math


@dataclass(frozen=True)
class DeviceProfile:
    device_id: str
    chip: str
    usable_memory_bytes: int
    speed_score: float          # Relative decode speed (e.g., M1=1.0, M4=1.75, M4Max=4.5)
    rtt_ms: float               # Measured RTT from initiator (0.0 for initiator itself)
    bandwidth_mbps: float       # Measured link bandwidth from initiator
    is_initiator: bool = False  # Initiator always owns rank 0 (raw prompt stays local)


@dataclass(frozen=True)
class ModelSpec:
    model_id: str
    total_layers: int
    hidden_size: int
    total_weight_bytes: int
    embedding_bytes: int        # Embedding + lm_head bytes (carried by rank 0 and last rank)
    kv_bytes_per_layer_per_token: int
    max_context_tokens: int = 8192
    activation_overhead_bytes: int = 256 * 1024 * 1024  # 256 MiB Metal/runtime scratch


@dataclass(frozen=True)
class StageAssignment:
    rank: int
    device_id: str
    chip: str
    layer_start: int
    layer_end: int              # Exclusive
    estimated_memory_bytes: int
    is_first: bool
    is_last: bool


@dataclass(frozen=True)
class WirePolicy:
    activation_dtype: str       # "bfloat16" or "int8"
    speculative_k: int          # 0 (off) or 4..8 draft tokens per RTT
    one_shot_prefill: bool
    tcp_nodelay: bool


@dataclass(frozen=True)
class ReplicaPlan:
    replica_id: int
    stages: list[StageAssignment]
    wire_policy: WirePolicy
    estimated_rtt_sum_ms: float


@dataclass(frozen=True)
class GroupPlacementPlan:
    model_id: str
    feasible: bool
    reason: str
    replicas: list[ReplicaPlan]
    unassigned_device_ids: list[str]

    def to_dict(self) -> dict:
        return asdict(self)


def bytes_per_layer(spec: ModelSpec) -> int:
    layer_weights = max(0, spec.total_weight_bytes - spec.embedding_bytes)
    per_layer_weight = math.ceil(layer_weights / spec.total_layers)
    per_layer_kv = spec.kv_bytes_per_layer_per_token * spec.max_context_tokens
    return per_layer_weight + per_layer_kv


def max_layers_for_device(device: DeviceProfile, spec: ModelSpec, *, is_first: bool, is_last: bool) -> int:
    fixed = spec.activation_overhead_bytes
    if is_first:
        fixed += spec.embedding_bytes
    if is_last and not is_first:
        fixed += spec.embedding_bytes
    avail = device.usable_memory_bytes - fixed
    if avail <= 0:
        return 0
    return int(avail // max(1, bytes_per_layer(spec)))


def _choose_wire_policy(devices: list[DeviceProfile]) -> WirePolicy:
    if len(devices) <= 1:
        return WirePolicy(activation_dtype="bfloat16", speculative_k=0, one_shot_prefill=True, tcp_nodelay=True)
    max_rtt = max(d.rtt_ms for d in devices[1:])
    min_bw = min(d.bandwidth_mbps for d in devices[1:])
    if max_rtt < 2.0 and min_bw >= 5000.0:
        # Thunderbolt / 10GbE: raw BF16 is fast and avoids quant noise; light speculation still helps large models
        return WirePolicy(activation_dtype="bfloat16", speculative_k=4, one_shot_prefill=True, tcp_nodelay=True)
    if max_rtt < 5.0:
        # Wired 1GbE / 2.5GbE
        return WirePolicy(activation_dtype="bfloat16", speculative_k=6, one_shot_prefill=True, tcp_nodelay=True)
    # Wi-Fi / WAN / WebRTC: compress activations to int8 and amortize RTT with K=6..8
    return WirePolicy(activation_dtype="int8", speculative_k=6 if max_rtt < 25.0 else 8,
                      one_shot_prefill=True, tcp_nodelay=True)


def _partition_layers(devices: list[DeviceProfile], spec: ModelSpec) -> list[StageAssignment] | None:
    """Assign contiguous layers across `devices` proportional to speed_score, respecting memory caps."""
    n = len(devices)
    if n == 0:
        return None
    caps = [
        max_layers_for_device(d, spec, is_first=(i == 0), is_last=(i == n - 1))
        for i, d in enumerate(devices)
    ]
    if any(c < 1 for c in caps) or sum(caps) < spec.total_layers:
        return None

    # Water-filling proportional to speed_score with capacity caps and minimum 1 layer per stage.
    counts = [1] * n
    remaining = spec.total_layers - n
    while remaining > 0:
        eligible = [i for i in range(n) if counts[i] < caps[i]]
        if not eligible:
            return None
        total_speed = sum(max(0.05, devices[i].speed_score) for i in eligible)
        # Allocate proportionally, rounding down first, then distribute remainder by highest fractional need.
        added = 0
        fracs = []
        for i in eligible:
            share = remaining * (max(0.05, devices[i].speed_score) / total_speed)
            room = caps[i] - counts[i]
            whole = min(room, int(share))
            counts[i] += whole
            added += whole
            fracs.append((share - whole, devices[i].speed_score, -i, i))
        remaining -= added
        if remaining > 0:
            fracs.sort(reverse=True)
            for _, _, _, i in fracs:
                if remaining == 0:
                    break
                if counts[i] < caps[i]:
                    counts[i] += 1
                    remaining -= 1

    bpl = bytes_per_layer(spec)
    stages = []
    cursor = 0
    for i, (d, count) in enumerate(zip(devices, counts)):
        is_first = i == 0
        is_last = i == n - 1
        fixed = spec.activation_overhead_bytes + (spec.embedding_bytes if (is_first or is_last) else 0)
        stages.append(StageAssignment(
            rank=i,
            device_id=d.device_id,
            chip=d.chip,
            layer_start=cursor,
            layer_end=cursor + count,
            estimated_memory_bytes=fixed + count * bpl,
            is_first=is_first,
            is_last=is_last,
        ))
        cursor += count
    assert cursor == spec.total_layers
    return stages


def _rank_peer_key(d: DeviceProfile):
    # Prefer lowest RTT first (bucketed to 2ms), then highest speed, then largest usable memory.
    return (int(d.rtt_ms // 2.0), -d.speed_score, -d.usable_memory_bytes)


def plan_group_placement(devices: list[DeviceProfile], spec: ModelSpec) -> GroupPlacementPlan:
    """Plan optimal pipeline(s) across a verified group of N devices.

    - Replica 0 always starts on the initiator (so raw prompts never leave it) and uses
      the minimum number of fastest/lowest-RTT peers required to fit the model cleanly.
    - Remaining devices are grouped into additional replicas whenever they can hold
      another full copy of the model, scaling group throughput without slowing down
      individual streams with unnecessary extra network hops.
    """
    if not devices:
        return GroupPlacementPlan(spec.model_id, False, "No compute-eligible devices in group.", [], [])

    initiators = [d for d in devices if d.is_initiator]
    if len(initiators) != 1:
        return GroupPlacementPlan(spec.model_id, False, "Exactly one initiator device is required.", [],
                                  [d.device_id for d in devices])
    initiator = initiators[0]
    peers = sorted([d for d in devices if not d.is_initiator], key=_rank_peer_key)

    # Find the smallest prefix [initiator] + peers[:k] that fits the model.
    primary_stages = None
    used_count = 0
    for k in range(0, len(peers) + 1):
        candidate = [initiator] + peers[:k]
        stages = _partition_layers(candidate, spec)
        if stages is not None:
            primary_stages = stages
            used_count = k
            break

    if primary_stages is None:
        total_avail_gb = sum(d.usable_memory_bytes for d in devices) / (1024 ** 3)
        need_gb = (spec.total_weight_bytes + spec.total_layers * spec.kv_bytes_per_layer_per_token * spec.max_context_tokens) / (1024 ** 3)
        return GroupPlacementPlan(
            spec.model_id,
            False,
            f"Group memory insufficient for {spec.model_id}: {total_avail_gb:.1f} GiB usable across {len(devices)} device(s), need ~{need_gb:.1f} GiB with KV cache.",
            [],
            [d.device_id for d in devices],
        )

    primary_devices = [initiator] + peers[:used_count]
    replicas = [
        ReplicaPlan(
            replica_id=0,
            stages=primary_stages,
            wire_policy=_choose_wire_policy(primary_devices),
            estimated_rtt_sum_ms=sum(d.rtt_ms for d in primary_devices[1:]),
        )
    ]

    # Greedily pack remaining verified peers into additional horizontal replicas.
    remaining = peers[used_count:]
    next_id = 1
    while remaining:
        formed = False
        for k in range(1, len(remaining) + 1):
            candidate = remaining[:k]
            stages = _partition_layers(candidate, spec)
            if stages is not None:
                replicas.append(ReplicaPlan(
                    replica_id=next_id,
                    stages=stages,
                    wire_policy=_choose_wire_policy(candidate),
                    estimated_rtt_sum_ms=sum(d.rtt_ms for d in candidate[1:]),
                ))
                remaining = remaining[k:]
                next_id += 1
                formed = True
                break
        if not formed:
            break

    return GroupPlacementPlan(
        model_id=spec.model_id,
        feasible=True,
        reason=f"Planned {len(replicas)} replica(s) across {len(devices) - len(remaining)}/{len(devices)} verified devices.",
        replicas=replicas,
        unassigned_device_ids=[d.device_id for d in remaining],
    )


# Reference spec for Qwen 3.8 27B 4-bit (64 layers, GQA-8 FP16 KV cache, ~15.6 GiB weights)
QWEN_27B_4BIT_SPEC = ModelSpec(
    model_id="qwen3.8-27b-abliterated-4bit",
    total_layers=64,
    hidden_size=5120,
    total_weight_bytes=int(15.6 * 1024 ** 3),
    embedding_bytes=int(0.85 * 1024 ** 3),
    kv_bytes_per_layer_per_token=4 * 1024,  # 8 KV heads * 128 head_dim * 2 (K+V) * 2B (fp16) = 4 KiB
    max_context_tokens=8192,
)
