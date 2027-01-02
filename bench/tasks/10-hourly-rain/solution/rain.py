from datetime import timedelta, timezone


def daily_totals(readings):
    """Sum hourly amounts for each station and complete UTC day."""
    days = {}
    conflicts = set()
    for station, end, amount in readings:
        start = end.astimezone(timezone.utc) - timedelta(hours=1)
        key = (station, start.date())
        hours = days.setdefault(key, {})
        if start.hour in hours and hours[start.hour] != amount:
            conflicts.add(key)
        hours[start.hour] = amount

    return {
        key: sum(hours.values())
        for key, hours in days.items()
        if len(hours) == 24 and key not in conflicts
    }
