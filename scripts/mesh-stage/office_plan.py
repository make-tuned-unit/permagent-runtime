#!/usr/bin/env python3
"""Compare local and contiguous-layer placements offline for one warm request.

No discovery, connections or execution. All inputs must refer to one pinned
model, prompt length, context reservation, runtime and load condition. See
docs/architecture/MESH_OFFICE.md for the cost model and limitations.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass, replace
import json
import math
from pathlib import Path

from placement import DeviceProfile, ModelSpec, assign_stages, max_layers_for_device, validate_inputs


@dataclass(frozen=True)
class Node:
    id: str
    usable_memory_bytes: int
    prefill_ms_per_layer: float   # entire prompt, already measured at prompt_tokens
    decode_ms_per_layer: float    # one subsequent token
    head_ms: float               # norm, projection and sampling, once per output


@dataclass(frozen=True)
class Link:
    source: str
    target: str
    rtt_ms: float                # small-message RTT under load
    goodput_mbps: float          # directional application payload rate

    def transfer(self, size: int) -> float:
        return self.rtt_ms / 2 + 0.008 * size / self.goodput_mbps


def _finite(value, minimum=0):
    return type(value) in (float, int) and math.isfinite(value) and value >= minimum


def _paths(names, start, links, prompt_bytes, step_bytes, steps):
    """Cheapest activation path for each (subset, tail), starting on this owner.

    The layer budget and head cost only depend on the subset and its endpoints.
    Keeping one path per state is therefore exact for this additive objective.
    """
    frontier = {(frozenset([start]), start): (0., (start,), 0., 0.)}
    while frontier:
        following = {}
        for (visited, tail), path in frontier.items():
            _, order, pre, step = path
            if tail == start or (tail, start) in links:
                reply = 0. if tail == start else links[tail, start].transfer(4)
                yield order, pre + reply, step + reply
            for dest in names:
                link = links.get((tail, dest))
                if dest in visited or link is None:
                    continue
                next_pre = pre + link.transfer(prompt_bytes)
                next_step = step + link.transfer(step_bytes)
                candidate = (next_pre + steps * next_step, order + (dest,), next_pre, next_step)
                key = (visited | {dest}, dest)
                if key not in following or candidate < following[key]:
                    following[key] = candidate
        frontier = following


def compare(*, model, initiator, devices, links, prompt_tokens, output_tokens, kv_slots=1):
    spec = ModelSpec(**model)
    if not 1 <= len(devices) <= 10:
        raise ValueError("Use 1 to 10 devices per candidate group.")
    if (not all(type(n) is int and n > 0 for n in (prompt_tokens, output_tokens, kv_slots))
            or type(spec.max_context_tokens) is not int
            or prompt_tokens + output_tokens > spec.max_context_tokens):
        raise ValueError("Reserve enough context for both prompt and output and at least one KV slot.")
    nodes = [Node(**row) for row in devices]
    profiles = [DeviceProfile(d.id, "", d.usable_memory_bytes, 1, 0, 1, d.id == initiator) for d in nodes]
    validate_inputs(profiles, spec)
    if not all(_finite(n.head_ms) and _finite(n.prefill_ms_per_layer) and n.prefill_ms_per_layer > 0
               and _finite(n.decode_ms_per_layer) and n.decode_ms_per_layer > 0 for n in nodes):
        raise ValueError("Supply finite positive layer times and nonnegative head times.")
    spec = replace(spec, kv_bytes_per_layer_per_token=spec.kv_bytes_per_layer_per_token * kv_slots)
    by_id = {d.id: d for d in nodes}
    profile = {d.device_id: d for d in profiles}
    if initiator not in by_id:
        raise ValueError("The requesting device must be present.")
    network = {}
    for row in links:
        link = Link(**row)
        key = (link.source, link.target)
        if (link.source == link.target or key in network or not all(k in by_id for k in key)
                or not _finite(link.rtt_ms) or not _finite(link.goodput_mbps) or link.goodput_mbps <= 0):
            raise ValueError("Supply one valid sample per directed link. Omit unmeasured links.")
        network[key] = link

    # One token returns with the last prefill activation. Subsequent tokens
    # traverse the complete chain serially. Keep the wire lossless throughout.
    steps = output_tokens - 1
    step_bytes = spec.hidden_size * 2
    prompt_bytes = step_bytes * prompt_tokens
    costs = {n.id: n.prefill_ms_per_layer + steps * n.decode_ms_per_layer for n in nodes}
    best = {}
    for order, pre_wire, step_wire in _paths(sorted(by_id), initiator, network, prompt_bytes, step_bytes, steps):
        if len(order) > spec.total_layers:
            continue
        group = [profile[i] for i in order]
        caps = [max_layers_for_device(d, spec, is_first=i == 0, is_last=i == len(group) - 1)
                for i, d in enumerate(group)]
        if min(caps) < 1 or sum(caps) < spec.total_layers:
            continue
        # For a single stream with uniform blocks, fill the lowest incremental
        # cost first. Balancing stage times optimizes a different objective.
        counts = [1] * len(group)
        remaining = spec.total_layers - len(group)
        for i in sorted(range(len(group)), key=lambda j: costs[order[j]]):
            extra = min(remaining, caps[i] - 1)
            counts[i] += extra
            remaining -= extra
        head = by_id[order[-1]].head_ms
        first = head + pre_wire + sum(by_id[k].prefill_ms_per_layer * c for k, c in zip(order, counts))
        step = head + step_wire + sum(by_id[k].decode_ms_per_layer * c for k, c in zip(order, counts))
        score = (first + steps * step, len(order), first, order)
        if len(order) in best and score >= best[len(order)][0]:
            continue
        stages = assign_stages(group, spec, counts)
        best[len(order)] = (score, dict(
            path=order, layers=counts,
            reserved_bytes=[s.estimated_memory_bytes for s in stages],
            headroom_bytes=[d.usable_memory_bytes - s.estimated_memory_bytes for d, s in zip(group, stages)],
            activation_bytes=(len(order) - 1) * (prompt_bytes + steps * step_bytes),
            first_token_ms=round(first, 3), next_token_ms=round(step, 3) if steps else None,
            first_network_ms=round(pre_wire, 3), next_network_ms=round(step_wire, 3) if steps else None,
            request_ms=round(score[0], 3),
        ))
    options = [option for _, option in sorted(best.values())]
    return dict(model=spec.model_id, estimate_only=True, wire="binary BF16", kv_slots=kv_slots,
                prompt_tokens=prompt_tokens, output_tokens=output_tokens,
                local_fits=1 in best, best_by_stage_count=options,
                decision=("no complete path within memory and link budgets" if not options
                          else "local" if len(options[0]["path"]) == 1 else "split"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('profile', type=Path, help='Offline JSON profile, e.g. office_example.json')
    args = parser.parse_args()
    try:
        result = compare(**json.loads(args.profile.read_text()))
    except (ValueError, TypeError, OSError, OverflowError) as exc:
        parser.error(str(exc))
    print(json.dumps(result, indent=2, allow_nan=False))
    return 0 if result['best_by_stage_count'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
