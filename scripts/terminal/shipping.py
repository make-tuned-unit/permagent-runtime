"""Demo with a deliberate bug. Orders of $50 or more ship free."""


def shipping_cents(subtotal_cents):
    if subtotal_cents > 5000:
        return 0
    return 495
