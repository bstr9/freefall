"""Pluggable speech-to-text. Specs:

  openai:<model>          OpenAI /v1/audio/transcriptions (e.g. gpt-4o-mini-transcribe)
  groq:<model>            any OpenAI-compatible transcription endpoint via base_urls
  gemini:<model>          Google Gemini generateContent with inline WAV audio
  whisper-local[:<model>] a Whisper server on this Mac (whisper.cpp or faster-whisper),
                          loopback only: the audio never leaves the machine (README: Voice that stays on your Mac)
  openai-compatible:<model> a local or self-hosted server; the key is optional
  deepseek:asr            DeepSeek /v1/tools/asr (one model, up to 120 s per request;
                          only when DeepSeek is the model, see cli.serve_notes)
  volcengine[:<resource>] Volcengine (ByteDance Doubao) SAUC bigmodel streaming ASR over
                          WebSocket; <resource> defaults to volc.seedasr.sauc.duration.
                          Auth: VOLCENGINE_API_KEY (new console X-Api-Key), or
                          VOLCENGINE_APP_ID + VOLCENGINE_ACCESS_TOKEN (old console).
  parakeet:v3, canary:180m-flash, whisper:small, whisper:turbo
                          a speech model on this computer, no key (audio/local_speech.py)
  fake:<text>             returns fixed text (tests)

`stt_language` (config, `--stt-language`) is an ISO 639-1 code such as "es"
sent as the transcription `language` (Gemini: named in its prompt); empty
means the service detects it.
"""

from __future__ import annotations

import asyncio
import base64
import io
import ipaddress
import json
import math
import re
import ssl
import struct
import time
import uuid
import wave
from typing import Any, Protocol

import certifi
import httpx

from ..config import Config, split_spec, ws_proxy
from ..providers._http import _safe_error_text, client
from .local_speech import LocalSpeechError, LocalTranscription, is_local

LOCAL_VENDOR = "whisper-local"
LOCAL_RATE = 16000  # what Whisper models take; resampling here keeps the server simple
LOCAL_DEFAULT_MODEL = "whisper-1"  # whisper.cpp ignores the name; faster-whisper servers want a real one

# Codes for the languages the docs and the app offer. Any ISO 639-1 code works.
LANGUAGES = {
    "en": "English",
    "es": "Spanish",
    "fr": "French",
    "de": "German",
    "pt": "Portuguese",
    "ar": "Arabic",
    "hi": "Hindi",
    "zh": "Chinese",
    "ja": "Japanese",
    "ko": "Korean",
    "ru": "Russian",
    "it": "Italian",
    "nl": "Dutch",
    "pl": "Polish",
    "tr": "Turkish",
    "uk": "Ukrainian",
}
_CODE = re.compile(r"^[a-z]{2,3}$")


def normalize_language(code: str | None) -> str:
    """ "es", "ES", "pt-BR", "pt_BR" -> "es", "es", "pt", "pt". "" or "auto" -> "".

    Whisper takes the bare ISO 639-1 code; the region only matters to the
    planner, which reads the same language either way."""
    raw = (code or "").strip().lower().replace("_", "-")
    if raw in {"", "auto", "detect"}:
        return ""
    base = raw.split("-", 1)[0]
    if not _CODE.match(base):
        raise ValueError(f"unknown language {code!r}: use an ISO 639-1 code such as es, fr or pt-BR, or auto")
    return base


def language_name(code: str | None) -> str:
    base = normalize_language(code)
    return LANGUAGES.get(base, base)


VENDOR_LABELS = {"openai": "OpenAI", "groq": "Groq", "deepseek": "DeepSeek", "gemini": "Gemini"}


class MissingSTTKey(RuntimeError):
    """The configured speech-to-text vendor has no key."""

    def __init__(self, name: str):
        super().__init__(f"no API key for STT {name}")
        vendor = split_spec(name)[0]
        self.vendor_label = VENDOR_LABELS.get(vendor, vendor)


def missing_key(stt: object) -> bool:
    """True when `stt` would refuse every utterance for want of a key, so a
    caller can say so before recording instead of after each utterance.
    Local, scripted and keyless backends have no key to miss. The backends'
    own transcribe() checks the same `key_missing`, so the two never disagree."""
    return getattr(stt, "key_missing", False) is True


class STT(Protocol):
    name: str

    async def transcribe(self, pcm: bytes, rate: int) -> str: ...


def pcm_to_wav(pcm: bytes, rate: int) -> bytes:
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)
    return buf.getvalue()


# Local OpenAI-compatible servers (LiteLLM, vLLM, faster-whisper-server, ...)
# often run without a key, like the openai-compatible planner provider.
KEYLESS_VENDORS = {"openai-compatible"}


class OpenAITranscription:
    def __init__(self, model: str, api_key: str | None, base_url: str, vendor: str = "openai", language: str = ""):
        self.model = model
        self.vendor = vendor
        self.name = f"{vendor}:{model}"
        self._key = api_key
        self.base_url = base_url
        self.language = normalize_language(language)
        self.last_ms = 0.0
        self.last_request: dict[str, str] = {}  # form fields of the last call (tests, logs); never the key

    def form(self) -> dict[str, str]:
        data = {"model": self.model, "response_format": "json"}
        if self.language:
            data["language"] = self.language
        return data

    @property
    def key_missing(self) -> bool:
        return not self._key and self.vendor not in KEYLESS_VENDORS

    async def transcribe(self, pcm: bytes, rate: int) -> str:
        if self.key_missing:
            raise MissingSTTKey(self.name)
        t0 = time.perf_counter()
        data = self.form()
        self.last_request = data
        resp = await client(self.base_url).post(
            f"{self.base_url}/audio/transcriptions",
            headers={"authorization": f"Bearer {self._key}"} if self._key else {},
            data=data,
            files={"file": ("audio.wav", pcm_to_wav(pcm, rate), "audio/wav")},
            timeout=httpx.Timeout(30.0),
        )
        self.last_ms = (time.perf_counter() - t0) * 1000
        if resp.status_code >= 400:
            raise RuntimeError(f"STT HTTP {resp.status_code}: {_safe_error_text(resp.content, 200)}")
        return (resp.json().get("text") or "").strip()


class GeminiTranscription:
    _PROMPT = "Transcribe this audio verbatim. Return only the spoken words, or an empty string if there is no speech."

    def __init__(self, model: str, api_key: str | None, base_url: str, language: str = ""):
        self.model = (model or "gemini-3.5-flash-lite").removeprefix("models/")
        self.name = f"gemini:{self.model}"
        self._key = api_key
        self.base_url = base_url
        self.language = normalize_language(language)
        self.last_ms = 0.0

    @property
    def prompt(self) -> str:
        if not self.language:
            return self._PROMPT
        return f"The speaker uses {language_name(self.language)}. " + self._PROMPT

    @property
    def key_missing(self) -> bool:
        return not self._key

    async def transcribe(self, pcm: bytes, rate: int) -> str:
        if self.key_missing:
            raise MissingSTTKey(self.name)
        audio_b64 = base64.b64encode(pcm_to_wav(pcm, rate)).decode("ascii")
        payload = {
            "contents": [
                {
                    "role": "user",
                    "parts": [
                        {"inline_data": {"mime_type": "audio/wav", "data": audio_b64}},
                        {"text": self.prompt},
                    ],
                }
            ],
            "generationConfig": {"temperature": 0.0, "maxOutputTokens": 256},
        }
        t0 = time.perf_counter()
        resp = await client(self.base_url).post(
            f"{self.base_url}/models/{self.model}:generateContent",
            headers={"x-goog-api-key": self._key, "content-type": "application/json"},
            json=payload,
            timeout=httpx.Timeout(30.0),
        )
        self.last_ms = (time.perf_counter() - t0) * 1000
        if resp.status_code >= 400:
            raise RuntimeError(f"STT HTTP {resp.status_code}: {_safe_error_text(resp.content, 200)}")
        parts = [
            part.get("text", "")
            for cand in resp.json().get("candidates", [])
            for part in cand.get("content", {}).get("parts", [])
            if part.get("text") and not part.get("thought")
        ]
        return "".join(parts).strip()


class LocalURLError(ValueError):
    """The local speech-to-text URL is not a loopback address."""


def loopback_url(url: str) -> str:
    """The base URL if it points at this Mac's loopback interface, else raise.

    Only literal 127.0.0.0/8 or ::1 pass: a name such as "localhost" could be
    pointed elsewhere in /etc/hosts, and anything else would send the audio
    off the Mac."""
    try:
        u = httpx.URL(url)
    except Exception as exc:
        raise LocalURLError(f"bad local speech-to-text URL {url!r}") from exc
    if u.scheme not in {"http", "https"} or not u.host:
        raise LocalURLError(f"local speech-to-text URL must be http://127.0.0.1:PORT/v1, got {url!r}")
    try:
        ok = ipaddress.ip_address(u.host).is_loopback
    except ValueError:
        ok = False
    if not ok:
        raise LocalURLError(f"local speech-to-text must listen on 127.0.0.1 (this Mac only), got host {u.host!r}")
    if u.userinfo:
        raise LocalURLError("local speech-to-text URL must not carry a user name or password")
    return str(u).rstrip("/")


class LocalWhisper(OpenAITranscription):
    """OpenAI-compatible transcription on a Whisper server bound to loopback.

    Audio stays on this Mac: the URL must be 127.0.0.1 or ::1, redirects are
    refused (never followed), proxy settings from the environment are ignored
    (a proxy would carry the audio off the Mac), and no key is sent."""

    def __init__(self, model: str, base_url: str, language: str = "", timeout_s: float = 60.0):
        super().__init__(model or LOCAL_DEFAULT_MODEL, None, loopback_url(base_url), LOCAL_VENDOR, language)
        self.timeout_s = timeout_s

    @property
    def key_missing(self) -> bool:
        return False  # a Whisper server on this Mac takes no key

    def _client(self) -> httpx.AsyncClient:
        return httpx.AsyncClient(
            trust_env=False, follow_redirects=False, timeout=httpx.Timeout(self.timeout_s, connect=2.0)
        )

    async def transcribe(self, pcm: bytes, rate: int) -> str:
        from .sources import resample

        t0 = time.perf_counter()
        data = self.form()
        self.last_request = data
        wav = pcm_to_wav(resample(pcm, rate, LOCAL_RATE), LOCAL_RATE)
        url = f"{self.base_url}/audio/transcriptions"
        try:
            async with self._client() as c:
                resp = await c.post(url, data=data, files={"file": ("audio.wav", wav, "audio/wav")})
        except httpx.TransportError as exc:
            # The message is the whole hint the app's 40-character overlay
            # shows; brain.log gets the detail. Only the loopback host and
            # port are named, never the URL's path or query.
            where = httpx.URL(self.base_url).netloc.decode("ascii")
            raise LocalSpeechError(
                "No local Whisper server. See Settings.",
                f"No local Whisper server answers at {where} ({type(exc).__name__}). Start it as in "
                "the README section Voice that stays on your Mac, pick a speech model on this Mac, or turn off Voice stays on this Mac "
                "in Settings > Voice.",
            ) from exc
        self.last_ms = (time.perf_counter() - t0) * 1000
        if resp.is_redirect or 300 <= resp.status_code < 400:
            # The audio reached the loopback server; only the redirect is not followed.
            raise LocalSpeechError(
                f"Local Whisper redirected (HTTP {resp.status_code}).",
                f"Local Whisper redirected (HTTP {resp.status_code}); not followed.",
            )
        if resp.status_code >= 400:
            # No server text: it can echo the transcript or the request.
            raise LocalSpeechError(
                f"Local Whisper error (HTTP {resp.status_code}).",
                f"Local Whisper error (HTTP {resp.status_code}). Try again or type.",
            )
        try:
            return (resp.json().get("text") or "").strip()
        except (ValueError, AttributeError):
            raise LocalSpeechError(
                "Local Whisper answer unreadable.", "Local Whisper returned an unreadable answer."
            ) from None


async def probe_local(base_url: str, timeout_s: float = 1.0) -> str:
    """Does a local Whisper server answer? Plain words, never raises.

    Asks for a tiny GET (the model list when the server has one, else its
    front page); sends no audio. Same loopback, no-redirect, no-proxy rules."""
    try:
        base = loopback_url(base_url)
    except LocalURLError as exc:
        return f"REFUSED: {exc}"
    origin = str(httpx.URL(base).copy_with(path="/", query=None, fragment=None))
    async with httpx.AsyncClient(trust_env=False, follow_redirects=False, timeout=timeout_s) as c:
        for url in (f"{base}/models", origin):
            try:
                r = await c.get(url)
            except httpx.TransportError:
                return f"not running ({base})"
            if r.is_redirect:
                return f"REFUSED: {url} redirects elsewhere"
            if r.status_code < 400:
                return f"answers at {base}"
    return f"answers at {base} (HTTP {r.status_code} on GET; transcription not checked)"


class AudioTooLong(RuntimeError):
    """The speech service takes shorter audio than this. Nothing was sent."""

    def __init__(self, vendor_label: str, seconds: float, limit_s: float):
        super().__init__(
            f"{vendor_label} speech-to-text takes at most {limit_s:.0f} s at a time; "
            f"this was {math.ceil(seconds)} s, so nothing was sent"
        )
        self.vendor_label, self.seconds, self.limit_s = vendor_label, seconds, limit_s


def pcm_seconds(pcm: bytes, rate: int) -> float:
    """Length of 16-bit mono PCM."""
    return len(pcm) / (2 * rate) if rate > 0 else 0.0


class DeepSeekTranscription:
    """The endpoint has no model field and detects the language itself."""

    MAX_SECONDS = 120.0  # DeepSeek's per-request audio cap

    def __init__(self, api_key: str | None, base_url: str):
        self.name = "deepseek:asr"
        self._key = api_key
        self.base_url = base_url
        self.last_ms = 0.0

    @property
    def key_missing(self) -> bool:
        return not self._key

    async def transcribe(self, pcm: bytes, rate: int) -> str:
        if self.key_missing:
            raise MissingSTTKey(self.name)
        # Checked before upload: a longer recording would only come back as an
        # error after leaving the Mac. (Push to talk can run past 2 minutes.)
        if (seconds := pcm_seconds(pcm, rate)) > self.MAX_SECONDS:
            raise AudioTooLong("DeepSeek", seconds, self.MAX_SECONDS)
        t0 = time.perf_counter()
        resp = await client(self.base_url).post(
            f"{self.base_url}/v1/tools/asr",
            headers={"authorization": f"Bearer {self._key}"},
            files={"file": ("audio.wav", pcm_to_wav(pcm, rate), "audio/wav")},
            timeout=httpx.Timeout(30.0),
        )
        self.last_ms = (time.perf_counter() - t0) * 1000
        if resp.status_code >= 400:
            raise RuntimeError(f"STT HTTP {resp.status_code}: {_safe_error_text(resp.content, 200)}")
        return (resp.json().get("text") or "").strip()


class VolcengineCredentials:
    """How a Volcengine (Doubao) speech call authenticates: a single API Key
    from the new console, or an App ID + Access Token pair from the old one."""

    def __init__(self, api_key: str = "", app_id: str = "", access_token: str = ""):
        self.api_key = api_key.strip()
        self.app_id = app_id.strip()
        self.access_token = access_token.strip()

    @property
    def complete(self) -> bool:
        return bool(self.api_key) or bool(self.app_id and self.access_token)

    @property
    def mode(self) -> str:
        return "api_key" if self.api_key else "app_id_token"

    def headers(self) -> dict[str, str]:
        if self.api_key:
            return {"X-Api-Key": self.api_key}
        return {"X-Api-App-Key": self.app_id, "X-Api-Access-Key": self.access_token}

    def secrets(self) -> tuple[str, ...]:
        """Values that must never appear in an error message or log."""
        return tuple(v for v in (self.api_key, self.app_id, self.access_token) if len(v) >= 8)


def volcengine_credentials(config: Config) -> VolcengineCredentials:
    """VOLCENGINE_API_KEY (new console) wins; else VOLCENGINE_APP_ID +
    VOLCENGINE_ACCESS_TOKEN (old console). All three follow `[keys]` /
    `--key-env` through config.api_key."""
    return VolcengineCredentials(
        api_key=config.api_key("volcengine") or "",
        app_id=config.api_key("volcengine_app_id") or "",
        access_token=config.api_key("volcengine_access_token") or "",
    )


DEFAULT_VOLCENGINE_BASE_URL = "https://openspeech.bytedance.com"
DEFAULT_VOLCENGINE_RESOURCE = "volc.seedasr.sauc.duration"
_VOLCENGINE_ASR_PATH = "/api/v3/sauc/bigmodel_nostream"
# Freefall's stt_language is an ISO 639-1 code; Volcengine wants a locale tag.
_VOLCENGINE_LANGUAGES = {
    "zh": "zh-CN",
    "en": "en-US",
    "ja": "ja-JP",
    "ko": "ko-KR",
    "de": "de-DE",
    "fr": "fr-FR",
    "es": "es-MX",
    "pt": "pt-BR",
    "ru": "ru-RU",
    "it": "it-IT",
    "ar": "ar-SA",
    "tr": "tr-TR",
    "vi": "vi-VN",
    "nl": "nl-NL",
    "pl": "pl-PL",
    "uk": "uk-UA",
    "id": "id-ID",
    "th": "th-TH",
    "ms": "ms-MY",
    "bn": "bn-BD",
    "el": "el-GR",
    "ro": "ro-RO",
    "ne": "ne-NP",
    "fil": "fil-PH",
    "yue": "yue-CN",
}


def _volc_frame(msg_type: int, flags: int, serialization: int, payload: bytes, seq: int | None = None) -> bytes:
    """An SAUC binary frame: 4-byte header, optional i32 sequence, u32 payload
    size, payload (all big-endian). Only positive/negative-sequence flags carry
    a sequence number (flags 0b0001 / 0b0011)."""
    out = bytearray([0x11, (msg_type << 4) | flags, (serialization << 4), 0x00])
    if flags in (0b0001, 0b0011):
        out.extend(struct.pack(">i", 0 if seq is None else seq))
    out.extend(struct.pack(">I", len(payload)))
    out.extend(payload)
    return bytes(out)


def _volc_parse_frame(data: bytes) -> dict[str, Any] | None:
    """Parse a server frame. Returns None when truncated or compressed (the
    client never asks for compression, so a compressed reply is unreadable)."""
    if len(data) < 8:
        return None
    header_size = (data[0] & 0x0F) * 4
    if header_size < 4 or len(data) < header_size + 4:
        return None
    msg_type = (data[1] >> 4) & 0x0F
    flags = data[1] & 0x0F
    compression = data[2] & 0x0F
    if compression != 0:
        return None
    offset = header_size
    seq: int | None = None
    if flags in (0b0001, 0b0011):
        if len(data) < offset + 4:
            return None
        seq = struct.unpack_from(">i", data, offset)[0]
        offset += 4
    if msg_type == 0b1111:  # error message: code u32, size u32, body
        if len(data) < offset + 8:
            return None
        code, size = struct.unpack_from(">II", data, offset)
        offset += 8
        if len(data) < offset + size:
            return None
        return {"type": msg_type, "flags": flags, "seq": seq, "code": code, "payload": data[offset : offset + size]}
    if len(data) < offset + 4:
        return None
    size = struct.unpack_from(">I", data, offset)[0]
    offset += 4
    if len(data) < offset + size:
        return None
    payload = data[offset : offset + size]
    final = flags in (0b0010, 0b0011) or (seq is not None and seq < 0)
    return {"type": msg_type, "flags": flags, "seq": seq, "payload": payload, "final": final}


def _volc_result_text(payload: bytes) -> str | None:
    """The transcript text in a full server response, or None when the payload
    is not a JSON result."""
    try:
        obj = json.loads(payload.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    if not isinstance(obj, dict):
        return None
    result = obj.get("result")
    if isinstance(result, list):
        result = result[0] if result else None
    if isinstance(result, dict):
        text = result.get("text")
        if isinstance(text, str):
            return text
    text = obj.get("text")
    return text if isinstance(text, str) else None


class VolcengineTranscription:
    """Volcengine (ByteDance Doubao) SAUC bigmodel ASR over WebSocket.

    Freefall transcribes one push-to-talk recording at release, so this uses
    the streaming-input endpoint (`bigmodel_nostream`, higher accuracy; it
    answers after the negative sequence frame). `volcengine:<resource-id>`
    picks the resource, default `volc.seedasr.sauc.duration` (Doubao streaming
    ASR 2.0, hourly). Auth: `X-Api-Key` (new console `VOLCENGINE_API_KEY`) or
    `X-Api-App-Key` + `X-Api-Access-Key` (old console `VOLCENGINE_APP_ID` +
    `VOLCENGINE_ACCESS_TOKEN`)."""

    MAX_SECONDS = 300.0

    def __init__(
        self,
        resource_id: str,
        credentials: VolcengineCredentials,
        base_url: str = DEFAULT_VOLCENGINE_BASE_URL,
        language: str = "",
        *,
        timeout_s: float = 20.0,
    ):
        self.resource_id = resource_id or DEFAULT_VOLCENGINE_RESOURCE
        self.name = f"volcengine:{self.resource_id}"
        self._creds = credentials
        self.base_url = base_url or DEFAULT_VOLCENGINE_BASE_URL
        self.language = normalize_language(language)
        self.timeout_s = timeout_s
        self.last_ms = 0.0

    @property
    def key_missing(self) -> bool:
        return not self._creds.complete

    def _scrub(self, text: str) -> str:
        from ..redact import redact

        return redact(text, self._creds.secrets())

    def ws_url(self) -> str:
        from urllib.parse import urlsplit, urlunsplit

        parts = urlsplit(self.base_url)
        scheme = "ws" if parts.scheme == "http" else "wss"
        path = parts.path.rstrip("/")
        if "/sauc/" not in path:
            path += _VOLCENGINE_ASR_PATH
        return urlunsplit((scheme, parts.netloc, path, "", ""))

    def first_request(self, uid: str) -> dict[str, Any]:
        audio: dict[str, Any] = {"format": "pcm", "rate": LOCAL_RATE, "bits": 16, "channel": 1, "codec": "raw"}
        # `language` is only accepted by the nostream endpoint (the default).
        if self.language and "nostream" in _VOLCENGINE_ASR_PATH:
            audio["language"] = _VOLCENGINE_LANGUAGES.get(self.language, self.language)
        return {
            "user": {"uid": uid},
            "audio": audio,
            "request": {
                "model_name": "bigmodel",
                "enable_itn": True,
                "enable_punc": True,
                "show_utterances": False,
            },
        }

    def headers(self, connect_id: str, request_id: str) -> dict[str, str]:
        headers = self._creds.headers()
        headers.update(
            {
                "X-Api-Resource-Id": self.resource_id,
                "X-Api-Connect-Id": connect_id,
                "X-Api-Request-Id": request_id,
                "X-Api-Sequence": "-1",
            }
        )
        return headers

    async def transcribe(self, pcm: bytes, rate: int) -> str:
        from websockets.asyncio.client import connect
        from websockets.exceptions import ConnectionClosed, InvalidStatus

        from .sources import resample

        if self.key_missing:
            raise MissingSTTKey(self.name)
        if (seconds := pcm_seconds(pcm, rate)) > self.MAX_SECONDS:
            raise AudioTooLong("Volcengine", seconds, self.MAX_SECONDS)

        data = resample(pcm, rate, LOCAL_RATE) if rate != LOCAL_RATE else pcm
        url = self.ws_url()
        connect_id = str(uuid.uuid4())
        request_id = str(uuid.uuid4())
        first = _volc_frame(
            0b0001,
            0b0001,
            0b0001,
            json.dumps(self.first_request(connect_id)).encode("utf-8"),
            seq=1,
        )
        # 200 ms of 16 kHz / 16-bit / mono PCM per audio frame.
        chunk_bytes = LOCAL_RATE * 2 // 5
        seq = 2
        frames: list[bytes] = [first]
        for i in range(0, len(data), chunk_bytes):
            frames.append(_volc_frame(0b0010, 0b0001, 0b0000, data[i : i + chunk_bytes], seq=seq))
            seq += 1
        # Empty negative-sequence frame: tells the server the audio is complete.
        frames.append(_volc_frame(0b0010, 0b0011, 0b0000, b"", seq=-seq))

        ssl_ctx = ssl.create_default_context(cafile=certifi.where()) if url.startswith("wss://") else None
        t0 = time.perf_counter()
        last_text: str | None = None
        try:
            async with connect(
                url,
                ssl=ssl_ctx,
                additional_headers=self.headers(connect_id, request_id),
                proxy=ws_proxy(url),
                open_timeout=min(10.0, self.timeout_s),
                ping_interval=None,
                max_size=4 * 1024 * 1024,
            ) as ws:
                for frame in frames:
                    await ws.send(frame)
                async with asyncio.timeout(self.timeout_s):
                    while True:
                        try:
                            raw = await ws.recv()
                        except ConnectionClosed as exc:
                            close = exc.rcvd or exc.sent
                            code = close.code if close is not None else 1006
                            if last_text is not None:
                                return last_text.strip()
                            raise RuntimeError(f"Volcengine ASR closed (code {code}) before a result") from None
                        if isinstance(raw, str):
                            raw = raw.encode("utf-8")
                        # Server event flag 0b0100 with event 152 (SessionFinished): no payload
                        # follows; fall back to the last transcript received.
                        if len(raw) >= 8 and raw[1] == 0x94 and struct.unpack_from(">I", raw, 4)[0] == 152:
                            if last_text is not None:
                                break
                            continue
                        parsed = _volc_parse_frame(raw)
                        if parsed is None:
                            continue
                        if parsed["type"] == 0b1111:
                            code = parsed.get("code")
                            body = _safe_error_text(parsed.get("payload", b""), 200)
                            raise RuntimeError(self._scrub(f"Volcengine ASR error {code}: {body}"))
                        if parsed["type"] != 0b1001:
                            continue
                        text = _volc_result_text(parsed["payload"])
                        if text is not None:
                            last_text = text
                        if parsed.get("final"):
                            break
                if last_text is None:
                    raise RuntimeError("Volcengine ASR returned no transcript")
                return last_text.strip()
        except InvalidStatus as exc:
            status = exc.response.status_code
            raise RuntimeError(f"STT HTTP {status}") from None
        except TimeoutError:
            if last_text is not None:
                return last_text.strip()
            raise RuntimeError("Volcengine ASR timed out waiting for a result") from None
        except OSError as exc:
            raise RuntimeError(self._scrub(f"Volcengine ASR connection failed: {exc}")) from None
        finally:
            self.last_ms = (time.perf_counter() - t0) * 1000


class SpeechOff(RuntimeError):
    """Push to talk is off: the planner runs on this computer and no speech
    model was picked for it (public #1220, safety/egress.keep_local)."""


class OffSTT:
    """stt = "off": refuses every utterance before any audio goes anywhere."""

    name = "off"

    async def transcribe(self, pcm: bytes, rate: int) -> str:
        raise SpeechOff("push to talk is off: pick a speech model on this computer, or set stt")


class FakeSTT:
    def __init__(self, text: str = ""):
        self.text = text
        self.name = "fake"
        self.calls = 0

    async def transcribe(self, pcm: bytes, rate: int) -> str:
        self.calls += 1
        # Partial transcripts grow with audio length, like a real recognizer.
        words = self.text.split()
        secs = len(pcm) / 2 / rate
        n = max(1, min(len(words), int(secs * 3)))
        return " ".join(words[:n])


def voice_stays_local(config: Config) -> bool:
    """True when speech-to-text is the loopback Whisper server or a speech
    model the brain runs itself ("Voice stays on this Mac"). Live mode, which
    streams the mic to its model, is refused then."""
    return split_spec(config.stt)[0] == LOCAL_VENDOR or is_local(config.stt)


def make_stt(spec: str, config: Config) -> STT:
    vendor, model = split_spec(spec)
    language = getattr(config, "stt_language", "")
    if vendor == "fake":
        return FakeSTT(model)
    if vendor == "off":
        return OffSTT()
    if vendor == LOCAL_VENDOR:
        return LocalWhisper(model, config.base_url_unchecked(LOCAL_VENDOR), language)
    if vendor in {"openai", "groq", "openai-compatible"}:
        return OpenAITranscription(model, config.api_key(vendor), config.base_url(vendor), vendor, language)
    if vendor == "deepseek":
        return DeepSeekTranscription(config.api_key("deepseek"), config.base_url("deepseek"))
    if is_local(spec):
        return LocalTranscription(spec, normalize_language(language))
    if vendor == "gemini":
        return GeminiTranscription(model, config.api_key("gemini"), config.base_url("gemini"), language)
    if vendor == "volcengine":
        base = config.base_url("volcengine") or DEFAULT_VOLCENGINE_BASE_URL
        return VolcengineTranscription(model, volcengine_credentials(config), base, language)
    raise ValueError(f"unknown STT {spec!r}")
