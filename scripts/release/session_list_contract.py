"""The isolated installed-core smoke must confirm both active and ended sessions."""
def verify_empty_session_list(data):
    if data != {"sessions": [], "ended": []}:
        raise ValueError("isolated desktop core must return no active or ended sessions")
