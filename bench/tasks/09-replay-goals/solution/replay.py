def goal_counts(events):
    """Each event is (run, shift, frame, kind). Frames start at zero.
    Only 'goal' and 'sub_action' matter. Count each goal record once.
    """
    first_action = {}
    goals = []
    for run, shift, frame, kind in events:
        key = (run, shift)
        if kind == "sub_action":
            first_action[key] = min(frame, first_action.get(key, frame))
        elif kind == "goal":
            goals.append((key, frame))

    early = sum(key not in first_action or frame < first_action[key] for key, frame in goals)
    return len(goals), early
