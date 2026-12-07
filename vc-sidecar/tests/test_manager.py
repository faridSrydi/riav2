import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(__file__)))

from manager import VoiceCallManager


class FakeNTgCalls:
    def __init__(self):
        self.created = {}
        self.connected = {}
        self.stopped = []

    def create_call(self, chat_id, media_desc):
        self.created[chat_id] = media_desc
        return '{"ufrag":"test","pwd":"secret","ssrc":12345}'

    def connect(self, chat_id, params_json):
        self.connected[chat_id] = params_json

    def stop(self, chat_id):
        self.stopped.append(chat_id)

    def change_stream(self, chat_id, media_desc):
        self.created[chat_id] = media_desc


class TestVoiceCallManager(unittest.IsolatedAsyncioTestCase):
    async def test_lifecycle_and_lazy_cleanup(self):
        created_instances = []

        def factory():
            inst = FakeNTgCalls()
            created_instances.append(inst)
            return inst

        mgr = VoiceCallManager(factory=factory, media_builder=lambda p: f"stream:{p}")

        with tempfile.NamedTemporaryFile(suffix=".mp3", delete=False) as tf:
            tf.write(b"fake-mp3")
            media_path = tf.name

        try:
            params = await mgr.create_call(user_id=1001, chat_id=-100999, media_path=media_path)
            self.assertIn("ufrag", params)
            self.assertEqual(mgr.stats()["active_engines"], 1)
            self.assertEqual(mgr.stats()["active_calls"], 1)

            await mgr.connect_call(user_id=1001, chat_id=-100999, sfu_params_json='{"transport":{}}')
            self.assertTrue(mgr.stats()["calls"][0]["connected"])
            self.assertEqual(created_instances[0].connected[-100999], '{"transport":{}}')

            removed = await mgr.leave_call(user_id=1001, chat_id=-100999)
            self.assertTrue(removed)
            # Engine must be reclaimed once user has 0 active calls!
            self.assertEqual(mgr.stats()["active_engines"], 0)
            self.assertEqual(mgr.stats()["active_calls"], 0)
        finally:
            os.remove(media_path)

    async def test_missing_media_raises(self):
        mgr = VoiceCallManager(factory=FakeNTgCalls, media_builder=lambda p: p)
        with self.assertRaises(FileNotFoundError):
            await mgr.create_call(user_id=1001, chat_id=-100999, media_path="/does/not/exist.mp3")

    async def test_ntgcalls_v2_signatures_and_relative_resources_path(self):
        import asyncio

        class FakeNTgCallsV2:
            def __init__(self):
                self.streams = {}
                self.connected = {}
                self.stopped = []

            def create_call(self, chat_id):
                # Real ntgcalls 2.x returns an asyncio.Future (NOT a coroutine!)
                fut = asyncio.get_running_loop().create_future()
                fut.set_result('{"ufrag":"v2","pwd":"ok","ssrc":999}')
                return fut

            def set_stream_sources(self, chat_id, mode, media_desc):
                self.streams[chat_id] = (mode, media_desc)
                fut = asyncio.get_running_loop().create_future()
                fut.set_result(None)
                return fut

            def connect(self, chat_id, params_json, is_presentation):
                self.connected[chat_id] = (params_json, is_presentation)
                fut = asyncio.get_running_loop().create_future()
                fut.set_result(None)
                return fut

            def stop(self, chat_id):
                self.stopped.append(chat_id)
                fut = asyncio.get_running_loop().create_future()
                fut.set_result(None)
                return fut

        inst = FakeNTgCallsV2()
        mgr = VoiceCallManager(factory=lambda: inst, media_builder=lambda p: f"v2stream:{p}")

        # Relative `./resources/cilikvc.mp3` should resolve against parent v2/resources/!
        params = await mgr.create_call(user_id=3003, chat_id=-100555, media_path="./resources/cilikvc.mp3")
        self.assertIn("v2", params)
        self.assertIn(-100555, inst.streams)

        await mgr.connect_call(user_id=3003, chat_id=-100555, sfu_params_json='{"transport":{}}')
        self.assertEqual(inst.connected[-100555], ('{"transport":{}}', False))

        await mgr.leave_call(user_id=3003, chat_id=-100555)
        self.assertEqual(inst.stopped, [-100555])

    async def test_cilikai_lifecycle_cleaned_on_leave(self):
        mgr = VoiceCallManager(factory=FakeNTgCalls, media_builder=lambda p: p)
        with tempfile.NamedTemporaryFile(suffix=".mp3", delete=False) as tf:
            tf.write(b"fake-mp3")
            media_path = tf.name
        try:
            await mgr.create_call(user_id=2002, chat_id=-100777, media_path=media_path)
            started = await mgr.start_cilikai(user_id=2002, chat_id=-100777)
            self.assertTrue(started)
            self.assertEqual(mgr.stats()["active_cilikai"], 1)

            async def fake_ai(q: str) -> str:
                return f"Jawaban untuk: {q}"

            def fake_tts(text: str, out_path: str) -> None:
                with open(out_path, "wb") as f:
                    f.write(b"fake-tts-mp3")

            ans = await mgr.ask_cilikai(
                user_id=2002,
                chat_id=-100777,
                query="halo cilik",
                ai_fn=fake_ai,
                tts_fn=fake_tts,
            )
            self.assertIn("halo cilik", ans)

            await mgr.leave_call(user_id=2002, chat_id=-100777)
            self.assertEqual(mgr.stats()["active_cilikai"], 0)
            self.assertEqual(mgr.stats()["active_calls"], 0)
        finally:
            os.remove(media_path)


if __name__ == "__main__":
    unittest.main()
