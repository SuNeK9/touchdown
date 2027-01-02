def goal_counts(events):
    """Each event is (run, shift, frame, kind). Frames start at zero.
    Only 'goal' and 'sub_action' matter. Count each goal record once.
    """
    acted = set()
    total = early = 0
    for run, shift, frame, kind in events:
        if kind == "sub_action":
            acted.add((run, shift))
        elif kind == "goal":
            total += 1
            if (run, shift) not in acted:
                early += 1
    return total, early
