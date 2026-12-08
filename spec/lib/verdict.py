"""Interpret a named full-trace witness, never TLC exit zero alone."""
import re
from ordering import unmatched


def interpret(events, result, text):
    frontiers = [set()]
    for count, body in re.findall(
            r'<<\s*"frontier-summary",\s*(\d+),\s*\{([^}]*)\}\s*>>', text, re.S):
        pending = {int(value) for value in re.findall(r"\d+", body)}
        if not pending <= set(range(1, len(events) + 1)):
            raise ValueError("invalid frontier index")
        consumed = set()
        for event in events:
            same = [i for i in pending if events[i - 1]["producer"] == event["producer"]]
            if not same or event["index"] < min(same):
                consumed.add(event["index"])
        if len(consumed) != int(count):
            raise ValueError("frontier count mismatch")
        frontiers.append(consumed)
    healthy = (result["resource_failure"] is None and result["state_directory_removed"]
               and 0 < result["states"] < 1_000_000)
    accepted = (healthy and result["exit"] == 12
                and "Invariant NoFullTrace is violated." in text
                and re.search(
                    r'<<\s*"terminal-witness",\s*' + str(len(events)) +
                    r',\s*\{\s*\}\s*>>', text) is not None
                and any(len(f) == len(events) for f in frontiers))
    rejected = (healthy and result["exit"] == 0
                and "Model checking completed. No error has been found." in text)
    closure_exhausted = any(f"Invariant {name}" in text
                            for name in ("ClosureBound", "ClosureWithinBound"))
    if closure_exhausted:
        healthy = False
        accepted = rejected = False
    event = unmatched(events, frontiers)
    return dict(accepted=accepted, rejected=rejected,
                no_verdict=not (accepted or rejected), events=len(events),
                closure_exhausted=closure_exhausted,
                consumed=max(map(len, frontiers)),
                first_unmatched=None if accepted else
                (event if event else {"terminal": "required terminal absent"}))
