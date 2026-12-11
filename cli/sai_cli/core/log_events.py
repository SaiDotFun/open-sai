"""Registry for diagnostic events emitted by the historical Python CLI."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass, field

SCHEMA_VERSION = 2
VOLATILE_FIELDS = (
    "ts",
    "pid",
    "runId",
    "callId",
    "durationMs",
    "version",
    "commandId",
    "endpointId",
)

COMMON_REQUIRED = {
    "schema": "integer",
    "ts": "string",
    "level": "string",
    "event": "string",
    "surface": "string",
    "pid": "integer",
    "version": "string",
    "runId": "string",
    "seq": "integer",
}
COMMON_OPTIONAL = {
    "command": "string",
    "tool": "string",
    "callId": "string",
    "commandId": "string",
    "truncated": "string[]",
}


@dataclass(frozen=True)
class Event:
    emitter: str
    levels: tuple[str, ...]
    required: dict[str, str] = field(default_factory=dict)
    optional: dict[str, str] = field(default_factory=dict)


EVENTS = {
    "command.start": Event("sai_cli.LoggedGroup.main", ("info",), {"argv": "string[]"}),
    "command.end": Event(
        "sai_cli.LoggedGroup.main",
        ("info", "warn"),
        {"exitCode": "integer", "durationMs": "integer"},
        {"code": "string", "error": "string", "intentKey": "string"},
    ),
    "doctor.result": Event(
        "sai_cli.doctor_command",
        ("info", "warn"),
        {
            "overall": "string",
            "fix": "boolean",
            "offline": "boolean",
            "checks": "object[]",
        },
        {"code": "string"},
    ),
    "intent.keeper": Event(
        "core.reconcile.reconcile",
        ("info",),
        {
            "intentKey": "string",
            "addr": "string",
            "endpoint": "string",
        },
        {
            "endpointId": "string",
            "kind": "string",
            "lifecycleStep": "string",
            "execActor": "string",
            "errorCode": "string",
            "txHash": "string",
            "txHashInvalid": "boolean",
            "found": "boolean",
            "code": "string",
        },
    ),
    "intent.reserved": Event(
        "core.storage.pending",
        ("info",),
        {
            "intentKey": "string",
            "kind": "string",
            "status": "string",
            "addr": "string",
            "endpoint": "string",
        },
        {"tradeId": "string", "endpointId": "string"},
    ),
    "intent.open_blocked": Event(
        "core.storage._check_open_pending",
        ("warn",),
        {
            "intentKey": "string",
            "addr": "string",
            "endpoint": "string",
            "code": "string",
        },
        {"endpointId": "string"},
    ),
    "intent.status": Event(
        "core.storage._log_status",
        ("info",),
        {
            "intentKey": "string",
            "kind": "string",
            "previous": "string",
            "status": "string",
            "addr": "string",
            "endpoint": "string",
        },
        {"code": "string", "endpointId": "string"},
    ),
    "intent.submitted": Event(
        "core.intents.submit",
        ("info",),
        {
            "intentKey": "string",
            "kind": "string",
            "addr": "string",
            "endpoint": "string",
        },
        {"txHash": "string", "txHashInvalid": "boolean", "endpointId": "string"},
    ),
    "intent.status_write_failed": Event(
        "core.intents._record_submission_status",
        ("warn",),
        {
            "intentKey": "string",
            "addr": "string",
            "endpoint": "string",
            "status": "string",
            "errorType": "string",
            "code": "string",
        },
        {"endpointId": "string"},
    ),
    "intent.wait.start": Event(
        "core.wait.for_intent_async",
        ("info",),
        {"intentKey": "string"},
        {
            "addr": "string",
            "endpoint": "string",
            "endpointId": "string",
            "timeoutMs": "integer",
        },
    ),
    "intent.wait.end": Event(
        "core.wait.for_intent_async",
        ("info", "warn", "error"),
        {"intentKey": "string", "status": "string", "durationMs": "integer"},
        {
            "addr": "string",
            "endpoint": "string",
            "endpointId": "string",
            "txHash": "string",
            "txHashInvalid": "boolean",
            "fillBlock": "integer",
            "code": "string",
            "error": "string",
        },
    ),
    "keeper.request": Event(
        "core.keeper._log_request",
        ("info", "warn"),
        {
            "operation": "string",
            "endpoint": "string",
            "authenticated": "boolean",
            "durationMs": "integer",
            "status": "string",
        },
        {
            "addr": "string",
            "intentKey": "string",
            "endpointId": "string",
            "code": "string",
            "error": "string",
            "httpStatus": "integer",
            "keeperErrors": "object[]",
            "keeperErrorCount": "integer",
        },
    ),
    "log.dropped": Event("core.log._write", ("warn",), {"count": "integer"}),
    "mcp.server_start": Event(
        "mcp_server.server.serve",
        ("info",),
        {"keeper": "string", "websocket": "string", "lcd": "string"},
    ),
    "mcp.tool_call": Event(
        "mcp_server.server.SaiMCP.call_tool",
        ("info",),
        {"tool": "string", "callId": "string", "arguments": "object"},
        {"unknownArguments": "integer"},
    ),
    "mcp.tool_result": Event(
        "mcp_server.server.SaiMCP.call_tool",
        ("info", "warn", "error"),
        {
            "tool": "string",
            "callId": "string",
            "ok": "boolean",
            "durationMs": "integer",
        },
        {
            "code": "string",
            "error": "string",
            "errorType": "string",
            "account": "string",
            "status": "string",
            "intentKey": "string",
            "previewDigest": "string",
        },
    ),
    "session.active": Event("core.storage.use_session", ("info",), {"addr": "string"}),
    "session.expired": Event(
        "core.session.check_active",
        ("warn",),
        {"expiresAt": "string", "code": "string"},
        {"addr": "string"},
    ),
    "session.removed": Event(
        "core.storage.delete_session",
        ("info", "warn"),
        optional={
            "addr": "string",
            "connectedAccounts": "integer",
            "code": "string",
            "reason": "string",
        },
    ),
    "session.saved": Event(
        "core.storage.save_session",
        ("info",),
        {"addr": "string", "expiresAt": "string", "connectedAccounts": "integer"},
        {"endpoint": "string"},
    ),
    "update.check": Event(
        "sai_cli.check_update",
        ("info", "warn"),
        {"ok": "boolean"},
        {
            "installed": "string",
            "latest": "string",
            "updateAvailable": "boolean",
            "installKind": "string",
            "code": "string",
            "error": "string",
        },
    ),
    "update.mcp_repair": Event(
        "core.updater.repair_after_update",
        ("info", "warn"),
        {"background": "boolean", "clients": "object[]", "notes": "string[]"},
    ),
    "update.result": Event(
        "sai_cli.log_update",
        ("info", "warn"),
        {"status": "string", "rolledBack": "boolean", "background": "boolean"},
        {
            "installed": "string",
            "target": "string",
            "message": "string",
            "code": "string",
        },
    ),
    "update.scheduled": Event("core.updater.tick", ("info",)),
    "watch.disconnected": Event(
        "sai_cli.watch_stream",
        ("warn",),
        {"code": "string", "errorType": "string", "endpoint": "string"},
    ),
}


def _matches_type(value: object, kind: str) -> bool:
    if kind.endswith("[]"):
        return isinstance(value, list) and all(
            _matches_type(item, kind[:-2]) for item in value
        )
    if kind == "string":
        return isinstance(value, str)
    if kind == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if kind == "boolean":
        return isinstance(value, bool)
    return isinstance(value, dict) and kind == "object"


def valid_event(line: Mapping[str, object]) -> bool:
    """Check a registered event, including context and writer fields."""
    name = line.get("event")
    spec = EVENTS.get(name) if isinstance(name, str) else None
    if spec is None or line.get("level") not in spec.levels:
        return False
    required = COMMON_REQUIRED | ({} if "truncated" in line else spec.required)
    fields = COMMON_OPTIONAL | spec.optional | spec.required | required
    return required.keys() <= line.keys() and all(
        key in fields and _matches_type(value, fields[key])
        for key, value in line.items()
    )
