"""Volcengine (Doubao) SAUC bigmodel speech-to-text (`stt = "volcengine:..."`).

The wire format is checked against a local fake WebSocket server: the two
auth modes (single API key, App ID + access token) set the right headers, the
binary frames (full client request, 200 ms audio frames, negative-sequence
final frame) parse, the final result text comes back, and an error frame or a
rejected handshake fails cleanly. No network beyond 127.0.0.1.
"""

import asyncio
import json
import struct

import pytest

from freefall.audio.stt import (
    DEFAULT_VOLCENGINE_RESOURCE,
    VolcengineCredentials,
    VolcengineTranscription,
    _volc_frame,
    _volc_parse_frame,
    _volc_result_text,
    make_stt,
    missing_key,
    volcengine_credentials,
)
from freefall.config import Config, load_config

RATE = 16000


class FakeVolc:
    """A minimal WebSocket server speaking the SAUC binary protocol."""

    def __init__(self, reply_text="open a new tab", error=None):
        self.reply_text = reply_text
        self.error = error
        self.path = ""
        self.headers: dict[str, str] = {}
        self.frames: list[dict] = []
        self.connected = asyncio.Event()

    async def handler(self, ws):
        self.path = ws.request.path
        self.headers = {k.lower(): v for k, v in ws.request.headers.items()}
        self.connected.set()
        async for raw in ws:
            if isinstance(raw, str):
                raw = raw.encode()
            parsed = _volc_parse_frame(raw)
            assert parsed is not None
            self.frames.append(parsed)
            if parsed.get("final"):
                if self.error is not None:
                    body = json.dumps({"error": self.error}).encode()
                    # Error frames: 4-byte header, error code (u32), message size (u32), body.
                    frame = bytes([0x11, 0xF0, 0x10, 0x00]) + struct.pack(">II", 45000001, len(body)) + body
                else:
                    body = json.dumps({"result": {"text": self.reply_text}}).encode()
                    frame = _volc_frame(0b1001, 0b0011, 0b0001, body, seq=parsed["seq"])
                await ws.send(frame)
                return


async def with_fake(monkeypatch, fake: FakeVolc, work):
    from websockets.asyncio.server import serve as ws_serve

    server = await ws_serve(fake.handler, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    monkeypatch.setenv("FREEFALL_VOLCENGINE_BASE_URL", f"http://127.0.0.1:{port}")
    try:
        return await work()
    finally:
        server.close()
        await server.wait_closed()


def pcm(seconds: float = 0.5, rate: int = RATE) -> bytes:
    return b"\x01\x00" * int(rate * seconds)


def test_a_single_api_key_sends_x_api_key_and_default_resource(monkeypatch):
    monkeypatch.setenv("VOLCENGINE_API_KEY", "test-api-key-1234")
    monkeypatch.delenv("VOLCENGINE_APP_ID", raising=False)
    monkeypatch.delenv("VOLCENGINE_ACCESS_TOKEN", raising=False)
    creds = volcengine_credentials(load_config(None))
    assert creds.complete and creds.mode == "api_key"
    assert creds.headers() == {"X-Api-Key": "test-api-key-1234"}
    assert not missing_key(make_stt("volcengine", Config()))


def test_an_app_id_and_access_token_send_both_old_console_headers(monkeypatch):
    monkeypatch.delenv("VOLCENGINE_API_KEY", raising=False)
    monkeypatch.setenv("VOLCENGINE_APP_ID", "app-1")
    monkeypatch.setenv("VOLCENGINE_ACCESS_TOKEN", "token-2")
    creds = volcengine_credentials(load_config(None))
    assert creds.complete and creds.mode == "app_id_token"
    assert creds.headers() == {"X-Api-App-Key": "app-1", "X-Api-Access-Key": "token-2"}
    assert not missing_key(make_stt("volcengine", Config()))


def test_an_incomplete_pair_is_missing_a_key(monkeypatch):
    monkeypatch.delenv("VOLCENGINE_API_KEY", raising=False)
    monkeypatch.setenv("VOLCENGINE_APP_ID", "app-1")
    monkeypatch.delenv("VOLCENGINE_ACCESS_TOKEN", raising=False)
    assert missing_key(make_stt("volcengine", Config()))


def test_the_frame_codec_round_trips_and_rejects_garbage():
    frame = _volc_frame(0b0001, 0b0001, 0b0001, b'{"x":1}', seq=7)
    assert frame[0] == 0x11 and frame[1] == 0x11 and frame[2] == 0x10 and frame[3] == 0x00
    parsed = _volc_parse_frame(frame)
    assert parsed and parsed["type"] == 0b0001 and parsed["seq"] == 7 and parsed["payload"] == b'{"x":1}'
    final = _volc_frame(0b0010, 0b0011, 0b0000, b"", seq=-3)
    assert _volc_parse_frame(final)["final"] is True
    assert _volc_parse_frame(b"short") is None
    assert _volc_result_text(b'{"result":[{"text":"hi"}]}') == "hi"
    assert _volc_result_text(b'{"result":{"text":"yo"}}') == "yo"
    assert _volc_result_text(b"not json") is None


def test_transcribe_sends_the_binary_protocol_and_returns_the_text(monkeypatch):
    monkeypatch.setenv("VOLCENGINE_API_KEY", "test-api-key-1234")
    fake = FakeVolc(reply_text="open a new tab")

    async def run():
        return await with_fake(monkeypatch, fake, lambda: make_stt("volcengine", load_config(None)).transcribe(pcm(0.5), RATE))

    text = asyncio.run(run())
    assert text == "open a new tab"
    assert fake.path == "/api/v3/sauc/bigmodel_nostream"
    assert fake.headers["x-api-key"] == "test-api-key-1234"
    assert "x-api-app-key" not in fake.headers
    assert fake.headers["x-api-resource-id"] == DEFAULT_VOLCENGINE_RESOURCE
    assert fake.headers["x-api-sequence"] == "-1"
    assert fake.headers["x-api-connect-id"] and fake.headers["x-api-request-id"]
    # First frame: full client request with JSON; then 200 ms audio frames; last frame is negative sequence.
    first = json.loads(fake.frames[0]["payload"].decode())
    assert first["request"]["model_name"] == "bigmodel"
    assert first["audio"] == {"format": "pcm", "rate": 16000, "bits": 16, "channel": 1, "codec": "raw"}
    audio_frames = fake.frames[1:-1]
    assert [len(f["payload"]) for f in audio_frames] == [6400, 6400, 3200]
    assert sum(len(f["payload"]) for f in audio_frames) == len(pcm(0.5))
    assert [f["seq"] for f in fake.frames[1:]] == [2, 3, 4, -5]
    assert fake.frames[-1]["payload"] == b"" and fake.frames[-1]["final"] is True


def test_old_console_auth_headers_reach_the_handshake(monkeypatch):
    monkeypatch.delenv("VOLCENGINE_API_KEY", raising=False)
    monkeypatch.setenv("VOLCENGINE_APP_ID", "app-1")
    monkeypatch.setenv("VOLCENGINE_ACCESS_TOKEN", "token-2")
    fake = FakeVolc(reply_text="hola")

    async def run():
        return await with_fake(monkeypatch, fake, lambda: make_stt("volcengine", load_config(None)).transcribe(pcm(0.1), RATE))

    assert asyncio.run(run()) == "hola"
    assert fake.headers["x-api-app-key"] == "app-1"
    assert fake.headers["x-api-access-key"] == "token-2"
    assert "x-api-key" not in fake.headers


def test_a_rejected_handshake_is_an_http_status_error(monkeypatch):
    monkeypatch.setenv("VOLCENGINE_API_KEY", "test-api-key-1234")

    async def run():
        from websockets.asyncio.server import serve as ws_serve

        async def reject(ws):
            return None

        async def process_request(connection, request):
            return connection.respond(401, "unauthorized")

        server = await ws_serve(reject, "127.0.0.1", 0, process_request=process_request)
        port = server.sockets[0].getsockname()[1]
        monkeypatch.setenv("FREEFALL_VOLCENGINE_BASE_URL", f"http://127.0.0.1:{port}")
        try:
            with pytest.raises(RuntimeError, match="STT HTTP 401"):
                await make_stt("volcengine", load_config(None)).transcribe(pcm(0.1), RATE)
        finally:
            server.close()
            await server.wait_closed()

    asyncio.run(run())


def test_an_error_frame_names_its_code_and_scrubs_the_key(monkeypatch):
    monkeypatch.setenv("VOLCENGINE_API_KEY", "test-api-key-1234")
    fake = FakeVolc(error={"message": "quota exceeded for test-api-key-1234"})

    async def run():
        with pytest.raises(RuntimeError) as exc:
            await with_fake(monkeypatch, fake, lambda: make_stt("volcengine", load_config(None)).transcribe(pcm(0.1), RATE))
        return str(exc.value)

    msg = asyncio.run(run())
    assert "Volcengine ASR error" in msg
    assert "test-api-key-1234" not in msg
    assert "[redacted]" in msg


def test_old_console_secrets_are_scrubbed_from_errors_too(monkeypatch):
    monkeypatch.delenv("VOLCENGINE_API_KEY", raising=False)
    monkeypatch.setenv("VOLCENGINE_APP_ID", "app-12345678")
    monkeypatch.setenv("VOLCENGINE_ACCESS_TOKEN", "token-secret-99")
    fake = FakeVolc(error={"message": "denied for token-secret-99"})

    async def run():
        with pytest.raises(RuntimeError) as exc:
            await with_fake(monkeypatch, fake, lambda: make_stt("volcengine", load_config(None)).transcribe(pcm(0.1), RATE))
        return str(exc.value)

    msg = asyncio.run(run())
    assert "token-secret-99" not in msg and "app-12345678" not in msg


def test_the_language_is_sent_as_a_volcengine_locale_tag(monkeypatch):
    monkeypatch.setenv("VOLCENGINE_API_KEY", "test-api-key-1234")
    monkeypatch.setenv("FREEFALL_STT_LANGUAGE", "zh")
    fake = FakeVolc(reply_text="scroll down")

    async def run():
        return await with_fake(monkeypatch, fake, lambda: make_stt("volcengine", load_config(None)).transcribe(pcm(0.1), RATE))

    assert asyncio.run(run()) == "scroll down"
    first = json.loads(fake.frames[0]["payload"].decode())
    assert first["audio"]["language"] == "zh-CN"


def test_a_custom_resource_id_is_used_in_the_header():
    stt = make_stt("volcengine:volc.bigasr.sauc.duration", Config())
    assert stt.resource_id == "volc.bigasr.sauc.duration"
    assert stt.headers("c", "r")["X-Api-Resource-Id"] == "volc.bigasr.sauc.duration"
    assert stt.ws_url() == "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel_nostream"


def test_the_base_url_path_is_respected_and_the_default_is_the_public_endpoint():
    stt = VolcengineTranscription("", VolcengineCredentials(api_key="k"), "")
    assert stt.ws_url() == "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel_nostream"
    custom = VolcengineTranscription("", VolcengineCredentials(api_key="k"), "https://gw.example")
    assert custom.ws_url() == "wss://gw.example/api/v3/sauc/bigmodel_nostream"
    explicit = VolcengineTranscription(
        "", VolcengineCredentials(api_key="k"), "wss://gw.example/api/v3/sauc/bigmodel_async"
    )
    assert explicit.ws_url() == "wss://gw.example/api/v3/sauc/bigmodel_async"


def test_doctor_names_volcengine_and_reports_the_missing_key(monkeypatch):
    from freefall.cli import voice_check

    for name in ("VOLCENGINE_API_KEY", "VOLCENGINE_APP_ID", "VOLCENGINE_ACCESS_TOKEN"):
        monkeypatch.delenv(name, raising=False)
    cfg = load_config(None, overrides={"stt": "volcengine"})
    line, fix = voice_check(cfg)
    assert line.startswith("volcengine, audio is sent to https://openspeech.bytedance.com")
    assert "key missing" in line and fix and "VOLCENGINE_API_KEY" in fix
    monkeypatch.setenv("VOLCENGINE_API_KEY", "test-api-key-1234")
    cfg = load_config(None, overrides={"stt": "volcengine"})
    line, fix = voice_check(cfg)
    assert "key missing" not in line and fix is None
    monkeypatch.delenv("VOLCENGINE_API_KEY", raising=False)
    monkeypatch.setenv("VOLCENGINE_APP_ID", "app-1")
    monkeypatch.setenv("VOLCENGINE_ACCESS_TOKEN", "token-2")
    line, fix = voice_check(load_config(None, overrides={"stt": "volcengine"}))
    assert "key missing" not in line and fix is None
