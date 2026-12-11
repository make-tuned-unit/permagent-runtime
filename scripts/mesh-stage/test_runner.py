from base64 import b64encode
import http.client
import json
import threading
import time
import unittest
import uuid

from runner import BadRequest, Stage, StageHandler, StageServer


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


class OriginTest(unittest.TestCase):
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
