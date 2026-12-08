"""Callback profile fields and finite domains. No inferred or invented events."""

FIELDS = {
    "Send": "connection request_id class operation task thread callback_token span_id",
    "Transmitted": "connection id class span_id",
    "ReceiveFrame": "connection expected_id received_id result_kind",
    "ValidateResponse": "connection id class decoded_kind result_kind",
    "ResponseReject": "connection id reason failed",
    "OperationError": "connection id class error_kind failed",
    "DecodeStart": "connection id task thread abi_class",
    "ReceiveDecoded": "connection outer_id result_kind",
    "ValidateDecoded": "connection outer_id operation error",
    "DecodeReject": "connection outer_id reason connection_failed",
    "ReceiveCallbackFrame": "connection outer_id token requested_bytes",
    "ValidateCallback": "connection outer_id token requested_bytes",
    "ReleaseBorrow": "connection outer_id token borrow_held",
    "CallbackResult": "connection outer_id token result_kind bytes",
    "CallbackReject": "connection outer_id received_id token reason",
    "QueueCallback": "connection outer_id token requested_bytes address",
    "MemorySend": "connection memory_id outer_id token task address bytes",
    "MemoryReceive": "connection memory_id outer_id token bytes result_kind",
    "MemoryReject": "connection memory_id token expected_length actual_length reason",
    "MemoryTake": "connection memory_id outer_id token class",
    "MemoryReply": "connection memory_id outer_id token bytes result_kind",
    "ReceiveCallbackResult": "connection outer_id token bytes result_kind",
    "CallbackReplyReject": "connection outer_id token incoming_kind incoming_id reason",
    "ServerTake": "connection id class operation",
    "ServerReply": "connection id class result_kind",
    "LaunchCapabilityReject": "connection id operation sandbox result_kind",
    "TestComplete": "test scenario expected_peer_ids assertions_complete",
}
SERVER = {"QueueCallback", "MemoryTake", "MemoryReply", "ReceiveCallbackResult",
          "CallbackReplyReject", "ServerTake", "ServerReply", "LaunchCapabilityReject"}
CONTROL = {"MemorySend", "MemoryReceive", "MemoryReject"}
SHARED = {"Send", "Transmitted", "ReceiveFrame", "ValidateResponse",
          "ResponseReject", "OperationError"}
ABI = set(FIELDS) - SERVER - CONTROL - SHARED
REJECTIONS = {"ResponseReject", "DecodeReject", "CallbackReject", "MemoryReject",
              "CallbackReplyReject"}


def natural(value, name, maximum=2**31 - 1, nullable=False):
    if nullable and value is None:
        return
    if type(value) is not int or not 0 <= value <= maximum:
        raise ValueError(f"unbounded or invalid {name}")


def validate(events, settings):
    ids = set()
    callbacks = []
    if len(events) > settings["max_events"]:
        raise ValueError("profile event bound exceeded")
    for event in events:
        action, fields, context = event["action"], event["fields"], event["context"]
        if action not in FIELDS or set(fields) != set(FIELDS[action].split()):
            raise ValueError(f"unknown or missing fields for {action}")
        if action != "TestComplete":
            if fields["connection"] not in settings["connections"]:
                raise ValueError("unregistered connection")
        if context.get("peer") not in settings["peers"]:
            raise ValueError("unregistered logical peer")
        if action in SERVER and context["peer"] != "PlatformServerThread":
            raise ValueError("wrong logical role")
        if action in CONTROL and context["peer"] != "ControlClient":
            raise ValueError("wrong control peer")
        if action in ABI and context["peer"] != "ABIClient":
            raise ValueError("wrong ABI peer")
        if action in SHARED:
            request_class = fields.get("class", context.get("class"))
            if request_class not in {"Decode", "ReadMemory", "Launch", "Poll"}:
                raise ValueError("missing or unknown client class")
            if context.get("class") != request_class:
                raise ValueError("conflicting client class")
            peer = "ABIClient" if request_class == "Decode" else "ControlClient"
            if context["peer"] != peer:
                raise ValueError("wrong shared client peer")
        for key in ("id", "request_id", "memory_id", "outer_id", "expected_id", "received_id",
                    "incoming_id", "token", "callback_token", "span_id"):
            if key in fields:
                natural(fields[key], key, nullable=True)
        for key in ("bytes", "requested_bytes", "expected_length", "actual_length", "address"):
            if key in fields:
                natural(fields[key], key, maximum=1_048_576, nullable=action in REJECTIONS
                        or action == "ReceiveCallbackFrame" or fields.get("result_kind") == "error")
        for key in ("failed", "borrow_held", "connection_failed", "assertions_complete"):
            if key in fields and type(fields[key]) is not bool:
                raise ValueError(f"invalid boolean {key}")
        for key in ("operation", "abi_class", "decoded_kind", "reason", "error_kind",
                    "incoming_kind", "test", "scenario", "sandbox"):
            if key in fields and (type(fields[key]) is not str or len(fields[key]) > 256):
                raise ValueError(f"invalid string {key}")
        if "error" in fields and fields["error"] is not None:
            if type(fields["error"]) is not str or len(fields["error"]) > 256:
                raise ValueError("invalid error")
        if "thread" in fields:
            natural(fields["thread"], "thread")
        if "task" in fields:
            if action == "MemorySend":
                task = fields["task"]
                if type(task) is not dict or set(task) != {"native_id", "generation"}:
                    raise ValueError("invalid task identity")
                for value in task.values():
                    natural(value, "task")
            else:
                natural(fields["task"], "task")
        if "result_kind" in fields and fields["result_kind"] not in {"ok", "error"}:
            raise ValueError("invalid result kind")
        if "class" in fields and fields["class"] not in {"Decode", "ReadMemory", "Launch", "Poll"}:
            raise ValueError("unexpected operation class")
        if action == "Send":
            if fields["class"] != fields["operation"] or fields["span_id"] is not None:
                raise ValueError("callback profile has no renewal span")
            ids.add(fields["request_id"])
        if action == "QueueCallback":
            callbacks.append(fields["token"])
        if action == "TestComplete":
            if (fields["test"] != settings["test"] or fields["scenario"] != "callback"
                    or fields["expected_peer_ids"] != settings["peers"]):
                raise ValueError("wrong test completion identity")
        ident = fields.get("request_id", fields.get("memory_id",
                           fields.get("id", fields.get("expected_id", 0))))
        valid = True
        if action == "ReceiveFrame":
            valid = fields["expected_id"] == fields["received_id"]
        elif action == "ReleaseBorrow":
            valid = not fields["borrow_held"]
        elif action == "ValidateDecoded":
            valid = fields["operation"] == "GetCwd" and fields["error"] is None
        elif action == "TestComplete":
            valid = fields["assertions_complete"]
        elif action == "LaunchCapabilityReject":
            valid = (fields["operation"] == "Launch"
                     and fields["sandbox"] == "UnsandboxedExperiment")
        event["observation"] = {
            "action": action, "id": ident or 0, "outer": fields.get("outer_id") or 0,
            "token": fields.get("token", fields.get("callback_token")) or 0,
            "bytes": fields.get("bytes", fields.get("requested_bytes")) or 0,
            "class": fields.get("class", "none"), "valid": valid,
            "success": fields.get("result_kind") == "ok",
            "received": fields.get("received_id") or 0,
            "incoming": fields.get("incoming_id") or 0,
            "expected": fields.get("expected_length") or 0,
            "actual": fields.get("actual_length") or 0,
            "failed": fields.get("failed", fields.get("connection_failed", False)),
            "reason": fields.get("reason", ""),
            "address": fields.get("address", 0),
        }
    if not ids or len(ids) > settings["max_requests"] or 0 in ids:
        raise ValueError("invalid finite request domain")
    if (callbacks != list(range(1, len(callbacks) + 1))
            or len(callbacks) > settings["callbacks"]):
        raise ValueError("callback fixture count or token sequence mismatch")
    return {"request_ids": sorted(ids), "callbacks": settings["callbacks"]}
