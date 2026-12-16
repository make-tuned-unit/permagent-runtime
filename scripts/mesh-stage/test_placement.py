import json
from pathlib import Path
import tempfile
import unittest

from placement import (
    DeviceProfile,
    ModelSpec,
    QWEN_27B_4BIT_SPEC,
    plan_group_placement,
)
from pipeline_stage import required_weight_keys, resolve_shard_files
from shard_download import select_shards_for_slice
from tb_launch import build_two_mac_plan


GIB = 1024 ** 3


class PlacementPlannerTests(unittest.TestCase):
    def test_qwen_27b_4bit_refuses_single_16gb_m4_and_splits_asymmetrically_across_m4_and_m1(self):
        m4 = DeviceProfile("m4", "Apple M4", int(11.5 * GIB), speed_score=1.75, rtt_ms=0.0, bandwidth_mbps=20000, is_initiator=True)
        solo = plan_group_placement([m4], QWEN_27B_4BIT_SPEC)
        self.assertFalse(solo.feasible)

        # Thunderbolt link between M4 and M1
        m1_tb = DeviceProfile("m1", "Apple M1", int(10.5 * GIB), speed_score=1.0, rtt_ms=0.2, bandwidth_mbps=20000)
        plan_tb = plan_group_placement([m4, m1_tb], QWEN_27B_4BIT_SPEC)
        self.assertTrue(plan_tb.feasible)
        self.assertEqual(len(plan_tb.replicas), 1)
        stages = plan_tb.replicas[0].stages
        self.assertEqual(len(stages), 2)
        self.assertEqual((stages[0].layer_start, stages[1].layer_end), (0, 64))
        self.assertEqual(stages[0].layer_end, stages[1].layer_start)
        # Faster M4 gets more layers than M1, and neither exceeds usable memory.
        self.assertGreater(stages[0].layer_end - stages[0].layer_start, stages[1].layer_end - stages[1].layer_start)
        self.assertLessEqual(stages[0].estimated_memory_bytes, m4.usable_memory_bytes)
        self.assertLessEqual(stages[1].estimated_memory_bytes, m1_tb.usable_memory_bytes)
        self.assertEqual(plan_tb.replicas[0].wire_policy.activation_dtype, "bfloat16")
        self.assertEqual(plan_tb.replicas[0].wire_policy.speculative_k, 0)

        # A slower link alone cannot qualify a lossy codec or a speculative draft.
        m1_wifi = DeviceProfile("m1", "Apple M1", int(10.5 * GIB), speed_score=1.0, rtt_ms=14.0, bandwidth_mbps=300)
        plan_wifi = plan_group_placement([m4, m1_wifi], QWEN_27B_4BIT_SPEC)
        self.assertTrue(plan_wifi.feasible)
        self.assertEqual(plan_wifi.replicas[0].wire_policy.activation_dtype, "bfloat16")
        self.assertEqual(plan_wifi.replicas[0].wire_policy.speculative_k, 0)

    def test_scaling_as_more_users_join_forms_replicas_instead_of_adding_serial_hops(self):
        m4 = DeviceProfile("m4", "Apple M4", int(11.5 * GIB), speed_score=1.75, rtt_ms=0.0, bandwidth_mbps=20000, is_initiator=True)
        m1 = DeviceProfile("m1", "Apple M1", int(10.5 * GIB), speed_score=1.0, rtt_ms=0.2, bandwidth_mbps=20000)
        peer_a = DeviceProfile("peer-a", "Apple M3", int(11.5 * GIB), speed_score=1.5, rtt_ms=12.0, bandwidth_mbps=400)
        peer_b = DeviceProfile("peer-b", "Apple M2", int(11.0 * GIB), speed_score=1.2, rtt_ms=18.0, bandwidth_mbps=350)

        plan = plan_group_placement([m4, m1, peer_a, peer_b], QWEN_27B_4BIT_SPEC)
        self.assertTrue(plan.feasible)
        # 4 devices form 2 fast 2-stage replicas rather than 1 slow 4-hop chain!
        self.assertEqual(len(plan.replicas), 2)
        self.assertEqual([s.device_id for s in plan.replicas[0].stages], ["m4", "m1"])
        self.assertEqual([s.device_id for s in plan.replicas[1].stages], ["peer-a", "peer-b"])
        self.assertEqual(plan.unassigned_device_ids, [])

    def test_large_70b_model_automatically_spans_four_devices_in_one_pipeline(self):
        spec_70b = ModelSpec(
            model_id="qwen-72b-4bit",
            total_layers=80,
            hidden_size=8192,
            total_weight_bytes=int(38.0 * GIB),
            embedding_bytes=int(1.2 * GIB),
            kv_bytes_per_layer_per_token=4 * 1024,
            max_context_tokens=4096,
        )
        devices = [
            DeviceProfile("m4", "Apple M4", int(12.0 * GIB), 1.75, 0.0, 20000, is_initiator=True),
            DeviceProfile("m1", "Apple M1", int(11.0 * GIB), 1.0, 0.2, 20000),
            DeviceProfile("m3", "Apple M3", int(12.0 * GIB), 1.5, 8.0, 500),
            DeviceProfile("m2", "Apple M2", int(12.0 * GIB), 1.2, 10.0, 500),
        ]
        plan = plan_group_placement(devices, spec_70b)
        self.assertTrue(plan.feasible)
        self.assertEqual(len(plan.replicas), 1)
        stages = plan.replicas[0].stages
        self.assertEqual(len(stages), 4)
        self.assertTrue(stages[0].is_first and not stages[0].is_last)
        self.assertTrue(not stages[1].is_first and not stages[1].is_last)
        self.assertTrue(not stages[2].is_first and not stages[2].is_last)
        self.assertTrue(not stages[3].is_first and stages[3].is_last)
        self.assertEqual(stages[-1].layer_end, 80)


class PipelineStageShardTests(unittest.TestCase):
    def test_three_rank_weight_key_selection_and_reindexing(self):
        all_keys = ["model.embed_tokens.weight", "model.norm.weight", "lm_head.weight"] + [
            f"model.layers.{i}.self_attn.q_proj.weight" for i in range(12)
        ]
        r0 = required_weight_keys(all_keys, 0, 5, is_first=True, is_last=False, tie_word_embeddings=False)
        r1 = required_weight_keys(all_keys, 5, 9, is_first=False, is_last=False, tie_word_embeddings=False)
        r2 = required_weight_keys(all_keys, 9, 12, is_first=False, is_last=True, tie_word_embeddings=False)

        self.assertIn("model.embed_tokens.weight", r0)
        self.assertNotIn("model.norm.weight", r0)
        self.assertEqual(r0["model.layers.4.self_attn.q_proj.weight"], "model.layers.4.self_attn.q_proj.weight")

        # Middle rank loads ZERO embeddings/norm/lm_head and re-indexes layers 5..8 -> 0..3
        self.assertNotIn("model.embed_tokens.weight", r1)
        self.assertNotIn("model.norm.weight", r1)
        self.assertNotIn("lm_head.weight", r1)
        self.assertEqual(r1["model.layers.5.self_attn.q_proj.weight"], "model.layers.0.self_attn.q_proj.weight")
        self.assertEqual(r1["model.layers.8.self_attn.q_proj.weight"], "model.layers.3.self_attn.q_proj.weight")

        # Last rank gets norm + lm_head + layers 9..11 -> 0..2
        self.assertIn("model.norm.weight", r2)
        self.assertIn("lm_head.weight", r2)
        self.assertNotIn("model.embed_tokens.weight", r2)
        self.assertEqual(r2["model.layers.9.self_attn.q_proj.weight"], "model.layers.0.self_attn.q_proj.weight")

    def test_multi_shard_index_opens_only_assigned_shards(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            index = {
                "weight_map": {
                    "model.embed_tokens.weight": "model-00001-of-00003.safetensors",
                    "model.layers.0.weight": "model-00001-of-00003.safetensors",
                    "model.layers.1.weight": "model-00002-of-00003.safetensors",
                    "model.layers.2.weight": "model-00003-of-00003.safetensors",
                    "model.norm.weight": "model-00003-of-00003.safetensors",
                }
            }
            (d / "model.safetensors.index.json").write_text(json.dumps(index))
            r1_shards = resolve_shard_files(d, {"model.layers.1.weight"})
            self.assertEqual(list(r1_shards.keys()), [d / "model-00002-of-00003.safetensors"])

    def test_shard_download_selects_only_tail_shards_for_m1(self):
        # Simulate a 4-shard 64-layer 27B model: shards 1-2 hold layers 0..31, shards 3-4 hold layers 32..63 + norm + lm_head
        weight_map = {"model.embed_tokens.weight": "model-00001-of-00004.safetensors"}
        for i in range(64):
            shard_idx = (i // 16) + 1
            weight_map[f"model.layers.{i}.self_attn.q_proj.weight"] = f"model-0000{shard_idx}-of-00004.safetensors"
        weight_map["model.norm.weight"] = "model-00004-of-00004.safetensors"
        weight_map["lm_head.weight"] = "model-00004-of-00004.safetensors"

        cfg = {"tie_word_embeddings": False}
        # M1 tail rank (layers 40..64) only needs shards 3 and 4 (skipping shards 1 and 2!)
        m1_shards = select_shards_for_slice(
            {"weight_map": weight_map}, cfg, 40, 64, is_first=False, is_last=True
        )
        self.assertEqual(m1_shards, [
            "model-00003-of-00004.safetensors",
            "model-00004-of-00004.safetensors",
        ])
        # M4 front rank (layers 0..40) needs shards 1, 2, 3 (skipping shard 4!)
        m4_shards = select_shards_for_slice(
            {"weight_map": weight_map}, cfg, 0, 40, is_first=True, is_last=False
        )
        self.assertEqual(m4_shards, [
            "model-00001-of-00004.safetensors",
            "model-00002-of-00004.safetensors",
            "model-00003-of-00004.safetensors",
        ])

    def test_tb_launch_builds_asymmetric_qwen27b_plan_for_thunderbolt_and_wifi(self):
        tb_plan = build_two_mac_plan(QWEN_27B_4BIT_SPEC, rtt_ms=0.2)
        self.assertTrue(tb_plan.feasible)
        self.assertEqual(tb_plan.replicas[0].wire_policy.activation_dtype, "bfloat16")
        s0, s1 = tb_plan.replicas[0].stages
        self.assertEqual((s0.layer_start, s1.layer_end), (0, 64))
        self.assertGreater(s0.layer_end - s0.layer_start, s1.layer_end - s1.layer_start)

        wifi_plan = build_two_mac_plan(QWEN_27B_4BIT_SPEC, rtt_ms=14.0)
        self.assertTrue(wifi_plan.feasible)
        self.assertEqual(wifi_plan.replicas[0].wire_policy.activation_dtype, "bfloat16")
        trial = build_two_mac_plan(QWEN_27B_4BIT_SPEC, rtt_ms=14.0, experimental_int8=True)
        self.assertEqual(trial.replicas[0].wire_policy.activation_dtype, "int8")


if __name__ == "__main__":
    unittest.main()
