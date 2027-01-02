def daily_totals(readings):
    """Sum hourly amounts for each station and complete UTC day."""
    days = {}
    for station, end, amount in readings:
        key = (station, end.date())
        days.setdefault(key, []).append(amount)

    return {key: sum(amounts) for key, amounts in days.items() if len(amounts) == 24}
