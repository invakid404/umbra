"""Instantiate finite callback identity domains extracted from the trace."""
import json


def prepare(work, trace, domains, settings):
    config = work / "callback.cfg"
    ids = ", ".join(str(value) for value in domains["request_ids"])
    config.write_text(
        "INIT TraceInit\nNEXT TraceNext\nINVARIANT NoImplicitResume\nINVARIANT NoFullTrace\n"
        "CHECK_DEADLOCK FALSE\n"
        "CONSTANTS\nRequestDeadline = TRUE\nEventRetention = TRUE\n"
        "ConnectionGuard = TRUE\nCollectionGuard = TRUE\nNestedReadService = TRUE\n"
        f"RequestIds = {{{ids}}}\nTraceFile = {json.dumps(str(trace))}\n"
        f"CallbackLimit = {domains['callbacks']}\nCallbackCount <- ObservedCallbacks\n"
        "InitialPhase <- CallbackInitialPhase\n"
        "InitialProgram <- CallbackInitialProgram\n"
    )
    return config
