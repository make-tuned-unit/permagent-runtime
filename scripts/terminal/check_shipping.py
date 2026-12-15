"""Run with permagent repair shipping.py check_shipping.py."""
import unittest

from shipping import shipping_cents


class ShippingTests(unittest.TestCase):
    def test_below_threshold(self):
        self.assertEqual(shipping_cents(4999), 495)

    def test_at_threshold(self):
        self.assertEqual(shipping_cents(5000), 0)

    def test_above_threshold(self):
        self.assertEqual(shipping_cents(5001), 0)
