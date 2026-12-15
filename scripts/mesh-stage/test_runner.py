from base64 import b64encode
import http.client
import json
import threading
import time
import unittest
from unittest.mock import patch
import uuid

from runner import BadRequest, MAX_RECENT_JOBS, Stage, StageHandler, StageServer, TTL_SECONDS


class EmptyModel:
    @staticmethod
    def make_cache():
        return []


def idle():
    stage = Stage.__new__(Stage)
    stage.rank = 1
    stage.pin = dict(modelId="example", revision="1", manifestSha256="x")
    stage.description = {"model": stage.pin, "role": "rank1"}
    stage.model = EmptyModel()
    stage.head_argmax = None
    stage.job = None
    stage.used = {}
    stage.admit_after = 0.0
    return stage


class AdmissionTest(unittest.TestCase):
    def setUp(self):
        self.stage = idle()
        self.request = dict(jobId=str(uuid.uuid4()), model=self.stage.pin, role="rank1",
                            maxPromptTokens=8, maxOutputTokens=2, expiresAt=int(time.time()*1000)+30000)

    def test_later_rank_accepts_only_metadata_and_exact_partition(self):
        for bad in ({"prompt": "private"}, {"model": {"modelId": "other"}}, {"role": "rank0"},
                    {"maxOutputTokens": 65}, {"expiresAt": int(time.time()*1000)-1},
                    {"jobId": "not-a-job"}, {"maxPromptTokens": True}):
            with self.subTest(bad=bad), self.assertRaises(BadRequest):
                self.stage.start({**self.request, **bad})
        self.assertIsNone(self.stage.job)

    def test_one_job_and_expired_or_closed_job_cannot_restart(self):
        self.stage.start(self.request)
        with self.assertRaises(BadRequest):
            self.stage.start({**self.request, "jobId": str(uuid.uuid4())})
        self.stage.job["deadline"] = time.monotonic()-1
        self.stage.expire()
        self.assertIsNone(self.stage.job)
        with self.assertRaises(BadRequest):
            self.stage.start(self.request)

    def test_incorrect_step_cannot_advance_cache(self):
        self.stage.start(self.request)
        with self.assertRaises(BadRequest):
            self.stage.step(self.request["jobId"], {"sequence": 10})
        self.assertEqual(self.stage.job["sequence"], 0)
        self.stage.mx = None
        illegal = dict(sequence=0, phase="decode", positionStart=0, positionCount=1, returnToken=True,
                       finalPrefill=False, hiddenSize=576, dtype="bfloat16", bytes=b64encode(bytes(1152)).decode())
        with self.assertRaises(BadRequest):
            self.stage.step(self.request["jobId"], illegal)
        self.assertIsNone(self.stage.job)

    def test_tokenization_cannot_extend_the_lease(self):
        self.stage.rank = 0
        self.stage.description["role"] = "rank0"
        self.stage.tokenizer = object()
        with patch("runner.time.monotonic", return_value=100) as clock:
            def slow_tokenizer(*_):
                clock.return_value += 31
                return None, [1]

            self.stage.chat_prompt = slow_tokenizer
            with self.assertRaisesRegex(BadRequest, "expired"):
                self.stage.start({**self.request, "role": "rank0", "prompt": "public"})
        self.assertIsNone(self.stage.job)

    def test_expiry_during_prefill_decode_or_final_answer_discards_result(self):
        for rank, result in [(1, {"accepted": True}), (1, {"tokenId": 42}),
                             (0, {"done": True, "answer": "late"})]:
            with self.subTest(result=result), patch("runner.time.monotonic", return_value=100) as clock:
                self.stage = idle()
                self.stage.start(self.request)
                self.stage.rank = rank

                def slow_step(job, data):
                    clock.return_value = job["deadline"]
                    if rank == 0:
                        self.stage.job = None  # front() clears the job before returning a final answer
                    return result

                self.stage.front = self.stage.back = slow_step
                with self.assertRaisesRegex(BadRequest, "expired"):
                    self.stage.step(self.request["jobId"], {"sequence": 0})
                self.assertIsNone(self.stage.job)
                with self.assertRaises(BadRequest):
                    self.stage.start(self.request)

    def test_wall_clock_expiry_after_sleep_also_closes_the_job(self):
        self.stage.start(self.request)
        with patch("runner.time.time_ns", return_value=self.request["expiresAt"] * 1_000_000):
            self.stage.expire()
        self.assertIsNone(self.stage.job)

    def test_cancellation_records_are_bounded_and_recover_after_overflow(self):
        with patch("runner.time.monotonic", return_value=100) as clock:
            for _ in range(MAX_RECENT_JOBS):
                self.stage.close(str(uuid.uuid4()))
            clock.return_value += 1
            self.stage.close(self.request["jobId"])
            self.assertEqual(len(self.stage.used), MAX_RECENT_JOBS)
            clock.return_value = 100 + TTL_SECONDS
            with self.assertRaises(BadRequest):
                self.stage.start(self.request)
            self.assertFalse(self.stage.used)
            clock.return_value += 1
            fresh = {**self.request, "jobId": str(uuid.uuid4())}
            self.assertEqual(self.stage.start(fresh), {"ready": True})


class OriginTest(unittest.TestCase):
    def test_idle_keep_alive_does_not_delay_close_on_another_connection(self):
        with StageServer(("127.0.0.1", 0), StageHandler) as server:
            server.stage, server.origin, server.auth = idle(), "tauri://localhost", b"Bearer test-token"
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            first = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=2)
            second = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=1)
            headers = {"Origin": server.origin, "Authorization": "Bearer test-token", "Content-Type": "application/json"}
            try:
                job = str(uuid.uuid4())
                request = dict(jobId=job, model=server.stage.pin, role="rank1",
                               maxPromptTokens=8, maxOutputTokens=2, expiresAt=int(time.time()*1000)+30000)
                first.request("POST", "/jobs", json.dumps(request), headers)
                self.assertEqual(json.loads(first.getresponse().read()), {"ready": True})
                self.assertIsNotNone(first.sock)
                # Browsers can choose a different pooled connection for /close.
                # It must not wait for the first socket's three-second timeout.
                second.request("POST", f"/jobs/{job}/close", b"{}", headers)
                self.assertEqual(json.loads(second.getresponse().read()), {"closed": True})
                self.assertIsNone(server.stage.job)
            finally:
                first.close()
                second.close()
                server.shutdown()
                thread.join(timeout=2)

    def test_close_overtaking_start_blocks_late_admission_and_spares_the_next_job(self):
        with StageServer(("127.0.0.1", 0), StageHandler) as server:
            server.stage, server.origin, server.auth = idle(), "tauri://localhost", b"Bearer test-token"
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()

            def post(path, data):
                client = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=3)
                try:
                    client.request("POST", path, json.dumps(data), {
                        "Origin": server.origin, "Authorization": "Bearer test-token",
                        "Content-Type": "application/json", "Connection": "close"})
                    response = client.getresponse()
                    return response.status, json.loads(response.read())
                finally:
                    client.close()

            try:
                first, second = str(uuid.uuid4()), str(uuid.uuid4())
                request = dict(jobId=first, model=server.stage.pin, role="rank1",
                               maxPromptTokens=8, maxOutputTokens=2, expiresAt=int(time.time()*1000)+30000)
                self.assertEqual(post(f"/jobs/{first}/close", {}), (200, {"closed": True}))
                self.assertEqual(post("/jobs", request)[0], 400)
                self.assertEqual(post("/jobs", {**request, "jobId": second}), (200, {"ready": True}))
                self.assertEqual(post(f"/jobs/{first}/close", {}), (200, {"closed": True}))
                self.assertEqual(server.stage.job["id"], second)
                self.assertEqual(post(f"/jobs/{second}/close", {}), (200, {"closed": True}))
                self.assertIsNone(server.stage.job)
                self.assertEqual(post("/jobs", {**request, "jobId": second})[0], 400)
            finally:
                server.shutdown()
                thread.join(timeout=2)

    def test_only_the_exact_app_origin_literal_host_and_code_can_use_the_stage(self):
        with StageServer(("127.0.0.1", 0), StageHandler) as server:
            server.stage, server.origin, server.auth = idle(), "tauri://localhost", b"Bearer test-token"
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                for change, code in [({}, 200), ({"Authorization": "Bearer other"}, 403),
                                     ({"Origin": "https://example.invalid"}, 403),
                                     ({"Host": "example.invalid"}, 403), ({"Origin": "null"}, 403)]:
                    client = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=2)
                    headers = {"Origin": server.origin, "Authorization": "Bearer test-token", "Content-Type": "application/json"}
                    client.request("POST", "/describe", b"{}", {**headers, **change})
                    response = client.getresponse()
                    self.assertEqual(response.status, code)
                    if code == 200:
                        self.assertEqual(json.loads(response.read())["role"], "rank1")
                    client.close()

                # Persistent HTTP/1.1 keep-alive reuses one socket across CORS preflight + multiple POSTs.
                client = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=2)
                headers = {"Origin": server.origin, "Authorization": "Bearer test-token", "Content-Type": "application/json"}
                client.request("OPTIONS", "/describe", b"", {"Origin": server.origin})
                opt = client.getresponse()
                opt.read()
                self.assertEqual(opt.status, 204)
                self.assertEqual(opt.getheader("Access-Control-Max-Age"), "600")
                for _ in range(3):
                    client.request("POST", "/describe", b"{}", headers)
                    resp = client.getresponse()
                    self.assertEqual(resp.status, 200)
                    self.assertEqual(json.loads(resp.read())["role"], "rank1")
                client.close()
            finally:
                server.shutdown()
                thread.join(timeout=2)


if __name__ == "__main__":
    unittest.main()
