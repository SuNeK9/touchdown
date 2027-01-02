class LookupFailed(Exception):
    def __init__(self, ids):
        super().__init__("lookup failed for " + ", ".join(ids))
        self.ids = ids


def map_ids(fetch, ids):
    """Map each id to the list of ids that a service holds for it.

    fetch(one) returns a list, which is empty when the service has nothing for that id,
    and raises OSError when the request itself fails.
    """
    result = {}
    failed = []
    for one in ids:
        try:
            result[one] = list(fetch(one))
        except OSError:
            failed.append(one)
    if failed:
        raise LookupFailed(failed)
    return result
