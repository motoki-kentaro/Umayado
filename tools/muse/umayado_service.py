"""Muse への音声メモの送信口（run.py から使う）。

musegadget の Service を継承し、SDK の文書（linux/AGENTS.md）で上書きしてよいとされている serve() だけを使う。
Muse につながっている間、自分のソケットを1つ開き、1行のJSONを受け取って、同じ接続で音声メモを送る。
SDK のファイルは書き換えない。

    {"session_id": "…", "voice": {"mime_type": "audio/wav", "data_base64": "…", "message": "[umayado] …"}}
    {"op": "status"}  何も送らず、Muse につながっているかだけを返す
"""

import asyncio
import base64
import json
import logging
import os
from pathlib import Path

from musegadget.service import Service

log = logging.getLogger("umayado")
SOCKET = Path("/run/musegadget/umayado.sock")
MAX_LINE = 4 * 1024 * 1024


def parse(line: bytes) -> tuple[str, bytes, str]:
    """(session_id, WAV, 添える1行)。形が違えば ValueError。"""
    r = json.loads(line)
    v = r.get("voice") if isinstance(r, dict) else None
    if not isinstance(v, dict) or v.get("mime_type") != "audio/wav":
        raise ValueError("voice must be {mime_type: audio/wav, data_base64, message}")
    sid, text, data = r.get("session_id"), v.get("message", ""), v.get("data_base64")
    # 専用サイドチャットの指定を必須にする。抜けると本チャットへ流れるため。
    if not isinstance(sid, str) or not sid or not sid.replace("-", "").isalnum() or not sid.isascii():
        raise ValueError("session_id is required (letters, digits and dashes)")
    if not isinstance(text, str) or not isinstance(data, str):
        raise ValueError("message and data_base64 must be strings")
    wav = base64.b64decode(data, validate=True)
    if wav[:4] != b"RIFF":
        raise ValueError("not a WAV")
    return sid, wav, text


class UmayadoService(Service):
    voice_socket = SOCKET

    async def serve(self, session, vm, stop):
        server = None
        try:
            server = await self._open_voice(session)
        except Exception as e:  # 送信口が開けなくても、Muse との接続は続ける
            log.warning("voice socket unavailable: %s", e)
        try:
            return await super().serve(session, vm, stop)
        finally:
            if server is not None:
                server.close()
                self.voice_socket.unlink(missing_ok=True)

    async def _open_voice(self, session):
        async def handle(reader, writer):
            try:
                line = await asyncio.wait_for(reader.readline(), 10)
                if json.loads(line) == {"op": "status"}:
                    reply = {"ok": True, "registered": session.registered.is_set()}
                else:
                    sid, wav, text = parse(line)
                    if not session.registered.is_set():
                        raise ConnectionError("not connected to the Muse")
                    reply = await session.send_voice(wav, sid, message=text)
            except Exception as e:
                reply = {"ok": False, "error": f"{type(e).__name__}: {e}"}
            try:
                writer.write(json.dumps(reply).encode() + b"\n")
                await writer.drain()
            except OSError:
                pass
            finally:
                writer.close()

        self.voice_socket.unlink(missing_ok=True)
        server = await asyncio.start_unix_server(handle, str(self.voice_socket), limit=MAX_LINE)
        if os.geteuid() == 0:
            os.chown(self.voice_socket, 0, self.executor.account.gid)
        os.chmod(self.voice_socket, 0o660)
        return server
