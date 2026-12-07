"""
FastAPI local IPC server for Cilik v2 Voice Sidecar (`ntgcalls`-only).
Listens strictly on localhost / Unix socket and authenticates every request with `X-VC-Token`.
"""

from __future__ import annotations

import logging
import os
import secrets
from typing import Optional

from fastapi import Depends, FastAPI, Header, HTTPException, status
from pydantic import BaseModel, Field

from manager import VoiceCallManager

logging.basicConfig(
    level=logging.INFO,
    format="[ %(levelname)s ] - %(name)s - %(message)s",
)

logger = logging.getLogger("cilik.vc_app")

EXPECTED_TOKEN = os.getenv("VC_SIDECAR_TOKEN", "")

app = FastAPI(title="Ria V2 VC Sidecar (ntgcalls-only)", version="2.0.0")
vc_manager = VoiceCallManager()


def verify_internal_token(x_vc_token: Optional[str] = Header(default=None)) -> None:
    expected = os.getenv("VC_SIDECAR_TOKEN", EXPECTED_TOKEN)
    if not expected:
        raise HTTPException(
            status_code=status.HTTP_503_SERVICE_UNAVAILABLE,
            detail="VC_SIDECAR_TOKEN is not configured",
        )
    if not x_vc_token or not secrets.compare_digest(x_vc_token, expected):
        raise HTTPException(
            status_code=status.HTTP_401_UNAUTHORIZED,
            detail="Invalid internal VC token",
        )


class CreateCallRequest(BaseModel):
    user_id: int
    chat_id: int
    media_path: str = Field(..., min_length=1)


class ConnectCallRequest(BaseModel):
    user_id: int
    chat_id: int
    sfu_params_json: str = Field(..., min_length=2)


class LeaveCallRequest(BaseModel):
    user_id: int
    chat_id: int


class AskCilikAiRequest(BaseModel):
    user_id: int
    chat_id: int
    query: str = Field(..., min_length=1)


@app.get("/v1/health")
async def health(_: None = Depends(verify_internal_token)):
    return {"ok": True, **vc_manager.stats()}


@app.post("/v1/calls/create")
async def create_call(
    req: CreateCallRequest,
    _: None = Depends(verify_internal_token),
):
    try:
        join_params = await vc_manager.create_call(
            user_id=req.user_id,
            chat_id=req.chat_id,
            media_path=req.media_path,
        )
        return {"ok": True, "join_params_json": join_params}
    except FileNotFoundError as exc:
        logger.warning("create_call media missing: %s", exc)
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    except Exception as exc:
        logger.exception("create_call failed for user_id=%s chat_id=%s", req.user_id, req.chat_id)
        raise HTTPException(status_code=500, detail=f"{type(exc).__name__}: {exc}") from exc


@app.post("/v1/calls/connect")
async def connect_call(
    req: ConnectCallRequest,
    _: None = Depends(verify_internal_token),
):
    try:
        await vc_manager.connect_call(
            user_id=req.user_id,
            chat_id=req.chat_id,
            sfu_params_json=req.sfu_params_json,
        )
        return {"ok": True}
    except KeyError as exc:
        raise HTTPException(status_code=404, detail=str(exc)) from exc
    except Exception as exc:
        logger.exception("connect_call failed for user_id=%s chat_id=%s", req.user_id, req.chat_id)
        raise HTTPException(status_code=500, detail=f"{type(exc).__name__}: {exc}") from exc


@app.post("/v1/calls/leave")
async def leave_call(
    req: LeaveCallRequest,
    _: None = Depends(verify_internal_token),
):
    removed = await vc_manager.leave_call(user_id=req.user_id, chat_id=req.chat_id)
    return {"ok": True, "was_active": removed}


@app.post("/v1/calls/cilikai/start")
async def start_cilikai(
    req: LeaveCallRequest,
    _: None = Depends(verify_internal_token),
):
    try:
        started = await vc_manager.start_cilikai(user_id=req.user_id, chat_id=req.chat_id)
        return {"ok": True, "started": started}
    except KeyError as exc:
        raise HTTPException(status_code=404, detail=str(exc)) from exc
    except Exception as exc:
        raise HTTPException(status_code=500, detail=str(exc)) from exc


@app.post("/v1/calls/cilikai/stop")
async def stop_cilikai(
    req: LeaveCallRequest,
    _: None = Depends(verify_internal_token),
):
    stopped = await vc_manager.stop_cilikai(user_id=req.user_id, chat_id=req.chat_id)
    return {"ok": True, "was_active": stopped}


@app.post("/v1/calls/cilikai/ask")
async def ask_cilikai(
    req: AskCilikAiRequest,
    _: None = Depends(verify_internal_token),
):
    try:
        answer = await vc_manager.ask_cilikai(
            user_id=req.user_id,
            chat_id=req.chat_id,
            query=req.query,
        )
        return {"ok": True, "answer": answer}
    except KeyError as exc:
        raise HTTPException(status_code=404, detail=str(exc)) from exc
    except Exception as exc:
        raise HTTPException(status_code=500, detail=str(exc)) from exc


if __name__ == "__main__":
    import uvicorn

    host = os.getenv("VC_SIDECAR_HOST", "127.0.0.1")
    port = int(os.getenv("VC_SIDECAR_PORT", "9002"))
    uvicorn.run(app, host=host, port=port)
