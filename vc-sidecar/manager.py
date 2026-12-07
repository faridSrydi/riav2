"""
Standalone NTgCalls WebRTC Engine Manager (MTProto-free!).

This sidecar NEVER logs into Telegram and NEVER holds any Telegram session/auth_key.
All MTProto signaling (phone.JoinGroupCall / phone.LeaveGroupCall) stays in Rust (grammers),
guaranteeing 0% risk of AUTH_KEY_DUPLICATED and full crash isolation from the Rust core.
"""

from __future__ import annotations

import asyncio
import inspect
import json
import logging
import os
import tempfile
import urllib.parse
import urllib.request
from dataclasses import dataclass
from typing import Any, Callable, Dict, Optional, Tuple

logger = logging.getLogger("cilik.vc_sidecar")


def _default_ntgcalls_factory() -> Any:
    from ntgcalls import NTgCalls  # type: ignore

    return NTgCalls()


def _resolve_media_path(media_path: str) -> str:
    """Resolve media_path robustly even if caller passed a relative `./resources/...` path."""
    if os.path.exists(media_path):
        return os.path.abspath(media_path)
    sidecar_dir = os.path.dirname(os.path.abspath(__file__))
    candidates = [
        os.path.abspath(os.path.join(sidecar_dir, "..", media_path)),
        os.path.abspath(os.path.join(sidecar_dir, "..", "resources", os.path.basename(media_path))),
        os.path.abspath(os.path.join("/opt/cilik-v2/resources", os.path.basename(media_path))),
    ]
    for cand in candidates:
        if os.path.exists(cand):
            return cand
    raise FileNotFoundError(f"Media file not found: {media_path}")


def _build_media_description(media_path: str) -> Any:
    """Build an ntgcalls MediaDescription audio stream via ffmpeg pipe (supports ntgcalls 2.x & 1.x)."""
    ffmpeg_cmd = (
        f'ffmpeg -loglevel panic -i "{media_path}" '
        f"-f s16le -ac 2 -ar 48000 pipe:1"
    )
    try:
        import ntgcalls  # type: ignore

        MediaDescription = ntgcalls.MediaDescription
        AudioDescription = ntgcalls.AudioDescription
        # ntgcalls >= 2.0 renamed InputMode -> MediaSource
        source_enum = getattr(ntgcalls, "MediaSource", None) or getattr(ntgcalls, "InputMode", None)
        if source_enum is None:
            raise ImportError("ntgcalls missing MediaSource/InputMode")
        shell_source = getattr(source_enum, "SHELL")

        try:
            audio = AudioDescription(
                media_source=shell_source,
                input=ffmpeg_cmd,
                sample_rate=48000,
                channel_count=2,
                keep_open=False,
            )
        except TypeError:
            try:
                audio = AudioDescription(
                    media_source=shell_source,
                    input=ffmpeg_cmd,
                    sample_rate=48000,
                    channel_count=2,
                )
            except TypeError:
                audio = AudioDescription(
                    input_mode=shell_source,
                    input=ffmpeg_cmd,
                    sample_rate=48000,
                    channel_count=2,
                )

        try:
            return MediaDescription(
                microphone=audio,
                speaker=None,
                camera=None,
                screen=None,
            )
        except TypeError:
            return MediaDescription(microphone=audio)
    except ImportError:
        return media_path


async def _maybe_await(val: Any) -> Any:
    """Await any awaitable (Python coroutine, asyncio.Future, or ntgcalls C++ Future)."""
    if inspect.isawaitable(val):
        return await val
    return val


async def _apply_stream_sources(engine: Any, chat_id: int, media_desc: Any) -> None:
    """Attach/swap audio stream on an existing call across ntgcalls 2.x and 1.x."""
    if hasattr(engine, "set_stream_sources"):
        try:
            from ntgcalls import StreamMode  # type: ignore
            mode = StreamMode.CAPTURE
        except Exception:
            mode = 0
        await _maybe_await(engine.set_stream_sources(chat_id, mode, media_desc))
        return
    if hasattr(engine, "change_stream"):
        await _maybe_await(engine.change_stream(chat_id, media_desc))
        return
    if hasattr(engine, "play"):
        await _maybe_await(engine.play(chat_id, media_desc))


@dataclass
class ActiveCallEntry:
    user_id: int
    chat_id: int
    media_path: str
    connected: bool = False


class VoiceCallManager:
    """Manages isolated NTgCalls instances keyed by `user_id`."""

    def __init__(
        self,
        factory: Optional[Callable[[], Any]] = None,
        media_builder: Optional[Callable[[str], Any]] = None,
    ) -> None:
        self._factory = factory or _default_ntgcalls_factory
        self._media_builder = media_builder or _build_media_description
        self._engines: Dict[int, Any] = {}
        self._calls: Dict[Tuple[int, int], ActiveCallEntry] = {}
        self._cilikai_tasks: Dict[Tuple[int, int], asyncio.Task] = {}
        self._lock = asyncio.Lock()

    def _get_or_create_engine(self, user_id: int) -> Any:
        engine = self._engines.get(user_id)
        if engine is None:
            engine = self._factory()
            self._engines[user_id] = engine
            logger.info("Initialized lazy NTgCalls engine for user_id=%s", user_id)
        return engine

    async def create_call(self, user_id: int, chat_id: int, media_path: str) -> str:
        """Create local WebRTC parameters JSON to be sent via Rust `phone.JoinGroupCall`."""
        resolved_path = _resolve_media_path(media_path)

        async with self._lock:
            engine = self._get_or_create_engine(user_id)
            media_desc = self._media_builder(resolved_path)

            # Stop any stale call for this (user_id, chat_id) so re-joining never throws ConnectionAlreadyExists
            if (user_id, chat_id) in self._calls and hasattr(engine, "stop"):
                try:
                    await _maybe_await(engine.stop(chat_id))
                except Exception:
                    pass
                self._calls.pop((user_id, chat_id), None)

            # Support both ntgcalls 2.x (`create_call(chat_id)` + `set_stream_sources`) and older 2-arg `create_call(chat_id, media_desc)`
            need_set_stream = False
            if hasattr(engine, "create_call"):
                if hasattr(engine, "set_stream_sources"):
                    try:
                        raw_params = await _maybe_await(engine.create_call(chat_id))
                        need_set_stream = True
                    except TypeError:
                        raw_params = await _maybe_await(engine.create_call(chat_id, media_desc))
                else:
                    try:
                        raw_params = await _maybe_await(engine.create_call(chat_id, media_desc))
                    except TypeError:
                        raw_params = await _maybe_await(engine.create_call(chat_id))
                        need_set_stream = True
            elif hasattr(engine, "create_group_call"):
                try:
                    raw_params = await _maybe_await(engine.create_group_call(chat_id, media_desc))
                except TypeError:
                    raw_params = await _maybe_await(engine.create_group_call(chat_id))
                    need_set_stream = True
            else:
                raise RuntimeError("Unsupported NTgCalls version: missing create_call")

            if need_set_stream:
                await _apply_stream_sources(engine, chat_id, media_desc)

            payload_str = str(raw_params) if raw_params is not None else ""
            # Validate JSON before handing to Rust `phone.JoinGroupCall`
            try:
                json.loads(payload_str)
            except Exception as exc:
                raise RuntimeError(
                    f"NTgCalls create_call returned invalid JSON payload: {payload_str[:160]!r}"
                ) from exc

            self._calls[(user_id, chat_id)] = ActiveCallEntry(
                user_id=user_id,
                chat_id=chat_id,
                media_path=resolved_path,
                connected=False,
            )
            logger.info("Created WebRTC join params for user_id=%s chat_id=%s", user_id, chat_id)
            return payload_str

    async def connect_call(self, user_id: int, chat_id: int, sfu_params_json: str) -> None:
        """Finalize WebRTC ICE/DTLS/SRTP handshake using Telegram SFU response JSON."""
        async with self._lock:
            engine = self._engines.get(user_id)
            if engine is None:
                raise KeyError(f"No NTgCalls engine active for user_id={user_id}")

            if hasattr(engine, "connect"):
                try:
                    await _maybe_await(engine.connect(chat_id, sfu_params_json, False))
                except TypeError:
                    await _maybe_await(engine.connect(chat_id, sfu_params_json))
            elif hasattr(engine, "connect_call"):
                try:
                    await _maybe_await(engine.connect_call(chat_id, sfu_params_json, False))
                except TypeError:
                    await _maybe_await(engine.connect_call(chat_id, sfu_params_json))
            else:
                raise RuntimeError("Unsupported NTgCalls version: missing connect")

            entry = self._calls.get((user_id, chat_id))
            if entry:
                entry.connected = True
            logger.info("Connected WebRTC voice stream for user_id=%s chat_id=%s", user_id, chat_id)

    async def leave_call(self, user_id: int, chat_id: int) -> bool:
        """Stop voice stream and release engine if user has no other active calls."""
        await self.stop_cilikai(user_id, chat_id)
        async with self._lock:
            engine = self._engines.get(user_id)
            removed = self._calls.pop((user_id, chat_id), None) is not None

            if engine is not None:
                try:
                    if hasattr(engine, "stop"):
                        await _maybe_await(engine.stop(chat_id))
                except Exception as exc:
                    logger.warning("Error stopping call (%s, %s): %s", user_id, chat_id, exc)

                # If user has no more active calls, release NTgCalls engine to reclaim RAM
                still_active = any(uid == user_id for (uid, _) in self._calls)
                if not still_active:
                    self._engines.pop(user_id, None)
                    logger.info("Released idle NTgCalls engine for user_id=%s", user_id)

            return removed

    async def change_stream(self, user_id: int, chat_id: int, media_path: str) -> None:
        """Hot-swap the audio stream playing inside an active NTgCalls voice chat."""
        resolved_path = _resolve_media_path(media_path)
        async with self._lock:
            engine = self._engines.get(user_id)
            if engine is None or (user_id, chat_id) not in self._calls:
                raise KeyError(f"No active call for user_id={user_id} chat_id={chat_id}")
            media_desc = self._media_builder(resolved_path)
            await _apply_stream_sources(engine, chat_id, media_desc)
            self._calls[(user_id, chat_id)].media_path = resolved_path

    async def ask_cilikai(
        self,
        user_id: int,
        chat_id: int,
        query: str,
        ai_fn: Optional[Callable[[str], Any]] = None,
        tts_fn: Optional[Callable[[str, str], Any]] = None,
    ) -> str:
        """Query AI, synthesize child-pitched Indonesian TTS audio, and stream into active VC."""
        key = (user_id, chat_id)
        if key not in self._calls:
            raise KeyError(f"No active call for user_id={user_id} chat_id={chat_id}")

        answer = await (ai_fn(query) if ai_fn else _query_ai_text(query))

        raw_mp3 = tempfile.NamedTemporaryFile(suffix=".mp3", delete=False)
        raw_mp3.close()
        pitched_mp3 = tempfile.NamedTemporaryFile(suffix="_child.mp3", delete=False)
        pitched_mp3.close()
        try:
            if tts_fn:
                await _maybe_await(tts_fn(answer, raw_mp3.name))
                play_path = raw_mp3.name
            else:
                await asyncio.to_thread(_synthesize_tts_mp3, answer, raw_mp3.name)
                pitched_ok = await _pitch_shift_child_voice(raw_mp3.name, pitched_mp3.name)
                play_path = pitched_mp3.name if pitched_ok else raw_mp3.name

            await self.change_stream(user_id, chat_id, play_path)
            return answer
        finally:
            # Schedule deferred cleanup so ffmpeg pipe finishes reading audio
            async def _cleanup_later(paths: Tuple[str, ...]) -> None:
                await asyncio.sleep(30)
                for p in paths:
                    try:
                        if os.path.exists(p):
                            os.remove(p)
                    except OSError:
                        pass

            asyncio.create_task(_cleanup_later((raw_mp3.name, pitched_mp3.name)))

    async def start_cilikai(self, user_id: int, chat_id: int) -> bool:
        """Start isolated CilikAI voice assistant task for an active WebRTC call."""
        key = (user_id, chat_id)
        async with self._lock:
            if key not in self._calls:
                raise KeyError(f"No active call for user_id={user_id} chat_id={chat_id}")
            if key in self._cilikai_tasks and not self._cilikai_tasks[key].done():
                return True

            async def _assistant_loop() -> None:
                logger.info("CilikAI voice loop active for user_id=%s chat_id=%s", user_id, chat_id)
                try:
                    while True:
                        await asyncio.sleep(5)
                except asyncio.CancelledError:
                    logger.info("CilikAI voice loop stopped for user_id=%s chat_id=%s", user_id, chat_id)
                    raise

            self._cilikai_tasks[key] = asyncio.create_task(_assistant_loop())
            return True

    async def stop_cilikai(self, user_id: int, chat_id: int) -> bool:
        """Cancel and clean up any running CilikAI voice assistant loop."""
        key = (user_id, chat_id)
        task = self._cilikai_tasks.pop(key, None)
        if task is not None:
            task.cancel()
            try:
                await task
            except asyncio.CancelledError:
                pass
            return True
        return False

    def stats(self) -> Dict[str, Any]:
        return {
            "active_engines": len(self._engines),
            "active_calls": len(self._calls),
            "active_cilikai": len(self._cilikai_tasks),
            "calls": [
                {
                    "user_id": e.user_id,
                    "chat_id": e.chat_id,
                    "connected": e.connected,
                }
                for e in self._calls.values()
            ],
        }


async def _query_ai_text(query: str) -> str:
    """Query OpenAI / Naze / Pollinations asynchronously for CilikAI voice replies."""
    import json

    openai_key = os.getenv("OPENAI_API_KEY", "").strip()
    naze_key = os.getenv("NAZE_API_KEY", "").strip()

    def _sync_fetch() -> str:
        if openai_key:
            model = os.getenv("OPENAI_MODEL", "gpt-4o-mini")
            body = json.dumps({
                "model": model,
                "messages": [
                    {"role": "system", "content": "Kamu adalah CilikAI, asisten suara berbahasa Indonesia yang ramah dan singkat."},
                    {"role": "user", "content": query},
                ],
            }).encode("utf-8")
            req = urllib.request.Request(
                "https://api.openai.com/v1/chat/completions",
                data=body,
                headers={"Authorization": f"Bearer {openai_key}", "Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=20) as resp:
                data = json.loads(resp.read().decode("utf-8"))
                return data["choices"][0]["message"]["content"].strip()

        if naze_key:
            qs = urllib.parse.urlencode({"query": query, "apikey": naze_key})
            with urllib.request.urlopen(f"https://api.naze.biz.id/ai/chat2?{qs}", timeout=15) as resp:
                data = json.loads(resp.read().decode("utf-8"))
                res = data.get("result")
                if isinstance(res, dict):
                    return str(res.get("text") or res.get("message") or "")
                if res:
                    return str(res)

        body = json.dumps({"messages": [{"role": "user", "content": query}], "model": "openai"}).encode("utf-8")
        req = urllib.request.Request(
            "https://text.pollinations.ai/",
            data=body,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=20) as resp:
            return resp.read().decode("utf-8", errors="ignore").strip()

    try:
        ans = await asyncio.to_thread(_sync_fetch)
        return ans or "Halo, CilikAI siap membantu!"
    except Exception as exc:
        logger.warning("CilikAI AI query failed: %s", exc)
        return "Maaf, CilikAI sedang mengalami gangguan koneksi ke server AI."


def _synthesize_tts_mp3(text: str, out_path: str) -> None:
    """Generate Indonesian TTS MP3 using gTTS."""
    from gtts import gTTS  # type: ignore

    speech = gTTS(text=text[:400], lang="id")
    speech.save(out_path)


async def _pitch_shift_child_voice(in_path: str, out_path: str) -> bool:
    """Shift voice pitch slightly upward via ffmpeg asetrate filter (matches v1 CilikAI voice)."""
    try:
        proc = await asyncio.create_subprocess_exec(
            "ffmpeg",
            "-y",
            "-i",
            in_path,
            "-af",
            "asetrate=44100*1.25,aresample=44100,atempo=0.88",
            out_path,
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )
        await proc.wait()
        return proc.returncode == 0 and os.path.exists(out_path) and os.path.getsize(out_path) > 512
    except Exception:
        return False
