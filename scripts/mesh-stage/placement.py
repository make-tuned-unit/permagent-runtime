#!/usr/bin/env python3
"""Capacity planner for already eligible devices.

Without inter-peer measurements, prefer fewer stages, then the best ranked
feasible devices. Replicas are independent groups with their own first rank.
This is a fit heuristic, not a speed prediction or authorization to run a job.
See office_plan.py for measured-link comparisons on small groups.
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
    per_layer_weight = (layer_weights + spec.total_layers - 1) // spec.total_layers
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


def _partition_layers(devices: list[DeviceProfile], spec: ModelSpec) -> list[StageAssignment] | None:
    """Assign contiguous layers across `devices` proportional to speed_score, respecting memory caps."""
    n = len(devices)
    if n == 0 or n > spec.total_layers:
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

    return assign_stages(devices, spec, counts)


def assign_stages(devices: list[DeviceProfile], spec: ModelSpec, counts: list[int]) -> list[StageAssignment]:
    n = len(devices)
    if len(counts) != n or sum(counts) != spec.total_layers or min(counts) < 1:
        raise ValueError("Each rank must own a nonempty contiguous range covering the model.")
    bpl = bytes_per_layer(spec)
    stages = []
    cursor = 0
    for i, (d, count) in enumerate(zip(devices, counts)):
        is_first = i == 0
        is_last = i == n - 1
        fixed = spec.activation_overhead_bytes + (spec.embedding_bytes if (is_first or is_last) else 0)
        if fixed + count * bpl > d.usable_memory_bytes:
            raise ValueError("Stage exceeds its device budget.")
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
    return (int(d.rtt_ms // 2.0), -d.speed_score, -d.usable_memory_bytes, d.device_id)


def validate_inputs(devices: list[DeviceProfile], spec: ModelSpec) -> None:
    sizes = (spec.total_layers, spec.hidden_size, spec.total_weight_bytes, spec.max_context_tokens)
    overheads = (spec.embedding_bytes, spec.kv_bytes_per_layer_per_token, spec.activation_overhead_bytes)
    if (any(type(x) is not int or x < 1 for x in sizes)
            or any(type(x) is not int or x < 0 for x in overheads)
            or spec.embedding_bytes >= spec.total_weight_bytes):
        raise ValueError("Invalid model dimensions or byte counts.")
    seen = set()
    for d in devices:
        if not isinstance(d.device_id, str) or not d.device_id.strip() or d.device_id in seen:
            raise ValueError("Each device needs a unique nonempty id.")
        seen.add(d.device_id)
        if (type(d.usable_memory_bytes) is not int or d.usable_memory_bytes < 0
                or type(d.is_initiator) is not bool
                or not all(type(x) in (float, int) and math.isfinite(x) and x >= 0
                           for x in (d.rtt_ms, d.speed_score, d.bandwidth_mbps))
                or d.speed_score == 0 or d.bandwidth_mbps == 0):
            raise ValueError("Invalid memory, speed or link profile.")


def _smallest_fit(pool: list[DeviceProfile], spec: ModelSpec, *, require_first: bool):
    # Endpoints pay for the embedding. A device can fit a middle layer but
    # no endpoint. Track both counts so a weak peer cannot block a later one.
    # For each capacity and endpoint count retain the shortest, best ranked
    # tuple. Each peer enters at most once. The primary first rank is fixed.
    states = {(0, 0): ()}
    for i, d in enumerate(pool):
        end = max_layers_for_device(d, spec, is_first=True, is_last=False)
        if end >= spec.total_layers and (not require_first or i == 0):
            return [d]
        middle = max_layers_for_device(d, spec, is_first=False, is_last=False)
        previous = states
        states = {} if require_first and i == 0 else states.copy()
        for (layers, ends), chosen in previous.items():
            if len(chosen) >= spec.total_layers:
                continue
            for add, is_end in ((end, True), (middle, False)):
                if not add or (is_end and ends == 2) or (not is_end and require_first and i == 0):
                    continue
                key = (min(spec.total_layers, layers + add), ends + int(is_end))
                path = chosen + ((i, is_end),)
                other = states.get(key)
                if other is None or (len(path), path) < (len(other), other):
                    states[key] = path
    path = states.get((spec.total_layers, 2))
    if not path:
        return []
    first, last = [pool[i] for i, endpoint in path if endpoint]
    return [first, *(pool[i] for i, endpoint in path if not endpoint), last]


def plan_group_placement(devices: list[DeviceProfile], spec: ModelSpec, *,
                         experimental_int8: bool = False) -> GroupPlacementPlan:
    ids = [d.device_id for d in devices]
    if not devices:
        return GroupPlacementPlan(spec.model_id, False, "No compute-eligible devices in group.", [], [])
    validate_inputs(devices, spec)
    initiators = [d for d in devices if d.is_initiator]
    if len(initiators) != 1:
        return GroupPlacementPlan(spec.model_id, False, "Exactly one initiator device is required.", [], ids)
    remaining = initiators + sorted([d for d in devices if not d.is_initiator], key=_rank_peer_key)
    replicas = []
    while remaining:
        group = _smallest_fit(remaining, spec, require_first=not replicas)
        if not group:
            break
        stages = _partition_layers(group, spec)
        if stages is None:
            raise ValueError("Inconsistent stage capacity.")
        # Link latency cannot establish parity or the acceptance rate of a
        # draft model. Report what the research launcher will actually run.
        policy = WirePolicy("int8" if experimental_int8 and len(group) > 1 else "bfloat16",
                            speculative_k=0, one_shot_prefill=True, tcp_nodelay=True)
        replicas.append(ReplicaPlan(len(replicas), stages, policy,
                                    sum(d.rtt_ms for d in group[1:])))
        remaining = [d for d in remaining if d not in group]
    if not replicas:
        return GroupPlacementPlan(spec.model_id, False,
            f"No fit for {spec.model_id} with the initiator first. Check endpoint weights, "
            "context KV cache and runtime reserve on each device.", [], ids)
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
