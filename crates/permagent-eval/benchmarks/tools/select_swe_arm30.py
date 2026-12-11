#!/usr/bin/env python3
"""Thin wrapper kept for the old entry point: same as `select_swe_arm.py --size 30`.

    python select_swe_arm30.py --out ../swe-arm-30.yaml --instances ../swe-arm-30.instances.jsonl
"""
import os
import runpy
import sys

sys.argv[1:1] = ["--size", "30"]
runpy.run_path(os.path.join(os.path.dirname(os.path.abspath(__file__)), "select_swe_arm.py"), run_name="__main__")
