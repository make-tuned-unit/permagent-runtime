from dataclasses import asdict
from itertools import permutations, product
import json
from pathlib import Path
import unittest

from office_plan import compare
from placement import DeviceProfile, ModelSpec, plan_group_placement


def device(name, size):
    return DeviceProfile(name, "", size, 1, 0 if name == "a" else 1, 100, name == "a")


# Each layer costs 10 bytes plus 10 for KV. Both endpoints need another 30.
TINY = ModelSpec("test", 4, 3, 70, 30, 1, 10, 0)


class FitTests(unittest.TestCase):
    def test_selects_a_non_prefix_and_does_not_strand_a_replica(self):
        group = [device(i, n) for i, n in zip("abcde", [70, 0, 70, 70, 70])]
        result = plan_group_placement(group, TINY)
        self.assertEqual([[s.device_id for s in r.stages] for r in result.replicas], [["a", "c"], ["d", "e"]])
        self.assertEqual(result.unassigned_device_ids, ["b"])

    def test_does_not_insert_an_unnecessary_hop(self):
        plan = plan_group_placement([device("a", 70), device("b", 50), device("c", 70)], TINY)
        self.assertEqual([s.device_id for s in plan.replicas[0].stages], ["a", "c"])

    def test_middle_only_node_and_duplicate_device(self):
        group = [device("a", 50), device("b", 50), device("c", 40)]
        plan = plan_group_placement(group, TINY)
        self.assertEqual([s.device_id for s in plan.replicas[0].stages], ["a", "c", "b"])
        with self.assertRaisesRegex(ValueError, "unique"):
            plan_group_placement(group + [group[2]], TINY)

    def test_small_groups_agree_with_exhaustive_search(self):
        for sizes in product([0, 20, 50, 70, 110], repeat=4):
            result = plan_group_placement([device(i, n) for i, n in zip("abcd", sizes)], TINY)
            expected = None
            for count in range(1, 5):
                for peers in permutations(sizes[1:], count - 1):
                    caps = [(n - (30 if i in (0, count-1) else 0)) // 20
                            for i, n in enumerate((sizes[0], *peers))]
                    if min(caps) >= 1 and sum(caps) >= 4:
                        expected = count
                        break
                if expected:
                    break
            self.assertEqual(len(result.replicas[0].stages) if result.feasible else None, expected, sizes)


class OfficeTests(unittest.TestCase):
    def setUp(self):
        self.profile = dict(model=asdict(TINY), initiator="a", prompt_tokens=4, output_tokens=2,
            devices=[dict(id=k, usable_memory_bytes=70, prefill_ms_per_layer=3,
                          decode_ms_per_layer=1, head_ms=2) for k in "abc"],
            links=[dict(source=s, target=t, rtt_ms=2, goodput_mbps=8)
                   for s, t in permutations("abc", 2)])

    def test_first_token_return_leg_and_exact_serialization(self):
        best = compare(**self.profile)["best_by_stage_count"][0]
        self.assertEqual(best["activation_bytes"], 30)
        self.assertEqual(best["first_network_ms"], 2.028)
        self.assertEqual(best["next_network_ms"], 2.010)
        self.assertEqual(best["request_ms"], 24.038)
        self.profile["output_tokens"] = 1
        best = compare(**self.profile)["best_by_stage_count"][0]
        self.assertEqual(best["request_ms"], 16.028)
        self.assertIsNone(best["next_token_ms"])

    def test_prefers_less_congested_device_and_respects_direction(self):
        self.profile["links"][0]["goodput_mbps"] = 0.01
        self.assertEqual(compare(**self.profile)["best_by_stage_count"][0]["path"], ("a", "c"))
        self.profile["links"] = [link for link in self.profile["links"] if link["target"] != "a"]
        self.assertFalse(compare(**self.profile)["best_by_stage_count"])

    def test_local_and_kv_reservation(self):
        self.profile["devices"][0]["usable_memory_bytes"] = 110
        self.assertEqual(compare(**self.profile)["decision"], "local")
        self.assertEqual(compare(**self.profile, kv_slots=2)["decision"], "split")
        self.assertFalse(compare(**self.profile, kv_slots=8)["best_by_stage_count"])

    def test_invalid_workload_and_unknown_timing(self):
        with self.assertRaises(ValueError):
            compare(**dict(self.profile, output_tokens=7))
        self.profile["links"][0]["rtt_ms"] = float("nan")
        with self.assertRaises(ValueError):
            compare(**self.profile)

    def test_office_example(self):
        example = json.loads(Path(__file__).with_name("office_example.json").read_text())
        best = compare(**example)["best_by_stage_count"][0]
        self.assertEqual(best["path"], ("desk", "studio"))
        self.assertEqual(best["layers"], [27, 37])
        self.assertEqual(best["first_network_ms"], 677.089)
        self.assertEqual(best["next_network_ms"], 6.328)
