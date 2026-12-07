"""Strict timestamp predecessors, never transitive tie buckets."""
from bisect import bisect_left

WINDOW_NS = 50_000


def prepare(events):
    """Return a stable merge with one-based predecessor/successor links."""
    events = sorted((dict(event) for event in events),
                    key=lambda e: (e["monotonic_ns"], e["producer"], e["seq"]))
    times = [e["monotonic_ns"] for e in events]
    previous = {}
    for index, event in enumerate(events, 1):
        producer = event["producer"]
        event["index"] = index
        event["time_predecessors"] = bisect_left(times, event["monotonic_ns"] - WINDOW_NS)
        event["process_predecessor"] = previous.get(producer, 0)
        event["process_successor"] = 0
        if producer in previous:
            events[previous[producer] - 1]["process_successor"] = index
        previous[producer] = index
    return events


def plain_eligible(events, consumed):
    return {
        e["index"] for e in events if e["index"] not in consumed
        and all(i in consumed for i in range(1, e["time_predecessors"] + 1))
        and (e["process_predecessor"] == 0 or e["process_predecessor"] in consumed)
    }


def candidates(events, consumed):
    pending = {e["index"] for e in events if e["index"] not in consumed
               and (e["process_predecessor"] == 0 or e["process_predecessor"] in consumed)}
    return {i for i in pending
            if all(j > events[i - 1]["time_predecessors"] for j in pending)}


def unmatched(events, frontiers):
    """Lowest unconsumed index at deepest frontier; lexicographic set tie break."""
    frontier = min(frontiers, key=lambda value: (-len(value), tuple(sorted(value))))
    return next((e for e in events if e["index"] not in frontier), None)


def validate_clock(clock, run, platform):
    if clock["run"] != run or clock["platform"] != platform:
        raise ValueError("clock identity mismatch")
    samples = clock["samples"]
    if len(samples) != 64:
        raise ValueError("clock requires 64 IPC brackets")
    for sent, child, received in samples:
        if any(type(value) is not int or value < 0 for value in (sent, child, received)):
            raise ValueError("invalid clock sample")
        if not sent <= child <= received:
            raise ValueError("child clock outside IPC bracket")
    widths = [received - sent for sent, _, received in samples]
    bound = sorted(widths)[len(widths) // 2]  # upper median, strict majority
    if clock["bound_ns"] != bound or bound > WINDOW_NS:
        raise ValueError("clock bound exceeds fixed tie window or is inconsistent")
