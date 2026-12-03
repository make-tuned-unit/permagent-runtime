#!/usr/bin/env python3
"""Focused Finance and Household production acceptance harness.

Exercises supported HTTP routes on a disposable, sandboxed `permagentd` and
isolated profile (never touching the installed daemon, keychain, private data,
brokerage bots, Picker execution, trading, or orders):
  1. Verifies Picker/Polybot disabled, ledger holdings source, no fundamentals.
  2. Adds one synthetic watchlist entry and one synthetic open ledger position.
  3. Ingests a synthetic 6-row household CSV, verifies dedup idempotency,
     recategorizes one transaction, and independently verifies household.recent
     and household.forecast durability and arithmetic.
  4. Brackets GET /api/finance with independent read-only Yahoo Finance chart
     requests. Independently recomputes and verifies the daemon's mark-to-market
     (market value, PnL, quote change arithmetic, and quote age/freshness) from
     its own timestamped quote even when external reference confirmation is
     unavailable (e.g. HTTP 429), while still recording external confirmation as
     unavailable and returning the nonzero provider-blocked exit code.
  5. Verifies USD identity FX and optionally reconciles USD/<FX_QUOTE>.
"""
from __future__ import annotations

import argparse
from datetime import date, datetime, timedelta, timezone
import json
import math
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent / "split-chat"))
from harness_common import free_port, request, sha_file, stop_group

YAHOO_CHART_BASE = "https://query1.finance.yahoo.com/v8/finance/chart"
YAHOO_USER_AGENT = (
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 "
    "(KHTML, like Gecko) Chrome/120.0 Safari/537.36"
)
SYMBOL_RE = re.compile(r"^[A-Za-z0-9.\-^=]{1,20}$")
CURRENCY_RE = re.compile(r"^[A-Za-z]{3}$")

EXIT_PASS = 0
EXIT_RECONCILIATION_FAILURE = 1
EXIT_PROVIDER_BLOCKED = 2
EXIT_STALE_DATA = 3

PRICE_TOLERANCE = 1e-6
BRACKET_REL_TOLERANCE = 0.005
MAX_BRACKET_WINDOW_SECS = 90
MAX_FUTURE_SKEW_SECS = 300
SYNTHETIC_ENTRY_PRICE = 150.25
SYNTHETIC_SHARES = 4


def utc_now() -> datetime:
    return datetime.now(timezone.utc)


def iso_utc(dt: datetime) -> str:
    return dt.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")


def truncate(value: str, limit: int = 240) -> str:
    cleaned = " ".join(value.split())
    return cleaned if len(cleaned) <= limit else cleaned[: limit - 3] + "..."


def is_finite(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def close(actual, expected: float, tol: float = PRICE_TOLERANCE) -> bool:
    return is_finite(actual) and abs(float(actual) - expected) <= tol


def rust_round_cents(value: float) -> float:
    """Match Rust's `(x * 100.0).round() / 100.0` (half away from zero)."""
    scaled = value * 100.0
    return (math.floor(scaled + 0.5) if scaled >= 0.0 else math.ceil(scaled - 0.5)) / 100.0


def parse_iso_utc(raw: str | None) -> datetime | None:
    if not isinstance(raw, str) or not raw.strip():
        return None
    text = raw.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        dt = datetime.fromisoformat(text)
    except ValueError:
        return None
    return dt.astimezone(timezone.utc) if dt.tzinfo is not None else None


def upload_csv(base: str, token: str, filename: str, csv_text: str, timeout: int = 30):
    boundary = "----PermagentFinanceAcceptanceBoundary"
    body = (
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="file"; filename="{filename}"\r\n'
        f"Content-Type: text/csv\r\n\r\n{csv_text}\r\n--{boundary}--\r\n"
    ).encode("utf-8")
    req = urllib.request.Request(
        base + "/api/finance/statements",
        data=body,
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": f"multipart/form-data; boundary={boundary}",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read()
            return resp.status, json.loads(raw) if raw else None
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        try:
            payload = json.loads(raw) if raw else None
        except Exception:
            payload = truncate(raw.decode("utf-8", errors="replace")) if raw else None
        return exc.code, payload


def fetch_yahoo_chart_quote(symbol: str, timeout: int = 12) -> dict:
    """Single read-only GET to the exact public Yahoo chart endpoint (no retries/evasion)."""
    url = f"{YAHOO_CHART_BASE}/{symbol}?interval=1d&range=1d"
    base = {
        "provider": "yahoo_finance_chart",
        "fetchedAtUtc": iso_utc(utc_now()),
        "symbol": symbol,
        "ok": False,
    }
    req = urllib.request.Request(
        url,
        headers={"User-Agent": YAHOO_USER_AGENT, "Accept": "application/json"},
        method="GET",
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            http_status, raw = int(resp.status), resp.read()
    except urllib.error.HTTPError as exc:
        detail = ""
        try:
            detail = json.loads(exc.read()).get("chart", {}).get("error", {}).get("description") or ""
        except Exception:
            pass
        kind = (
            "provider_refusal" if exc.code in (401, 403, 429)
            else "provider_outage" if exc.code >= 500
            else "provider_error"
        )
        suffix = f": {truncate(detail, 160)}" if detail else ""
        return {**base, "httpStatus": int(exc.code), "errorKind": kind, "error": f"HTTP {exc.code}{suffix}"}
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        return {**base, "errorKind": "provider_outage", "error": truncate(f"network failure: {exc}", 180)}

    try:
        body = json.loads(raw)
    except json.JSONDecodeError as exc:
        return {**base, "httpStatus": http_status, "errorKind": "provider_malformed_response", "error": truncate(f"invalid JSON: {exc}", 180)}

    chart = body.get("chart") if isinstance(body, dict) else None
    if not isinstance(chart, dict):
        return {**base, "httpStatus": http_status, "errorKind": "provider_malformed_response", "error": "missing chart object"}
    if chart.get("error"):
        err = chart["error"]
        desc = err.get("description") if isinstance(err, dict) else str(err)
        return {**base, "httpStatus": http_status, "errorKind": "provider_error", "error": truncate(f"chart error: {desc}", 180)}

    results = chart.get("result")
    meta = results[0].get("meta") if isinstance(results, list) and results and isinstance(results[0], dict) else None
    if not isinstance(meta, dict):
        return {**base, "httpStatus": http_status, "errorKind": "provider_malformed_response", "error": "chart.result[0].meta missing"}

    raw_price = meta.get("regularMarketPrice")
    chart_range = meta.get("range")
    is_single_day_chart = isinstance(chart_range, str) and chart_range.lower() == "1d"
    raw_prev = None
    for key in ("regularMarketPreviousClose", "previousClose"):
        candidate = meta.get(key)
        if is_finite(candidate):
            raw_prev = candidate
            break
    if raw_prev is None and is_single_day_chart:
        candidate = meta.get("chartPreviousClose")
        if is_finite(candidate):
            raw_prev = candidate
    price = float(raw_price) if is_finite(raw_price) else None
    prev_close = float(raw_prev) if is_finite(raw_prev) else None
    change = (price - prev_close) if price is not None and prev_close is not None and prev_close != 0.0 else None
    change_pct = (change / prev_close * 100.0) if change is not None and prev_close is not None and prev_close != 0.0 else None
    raw_ts = meta.get("regularMarketTime")
    epoch = int(raw_ts) if isinstance(raw_ts, int) and not isinstance(raw_ts, bool) else None
    quoted_at = iso_utc(datetime.fromtimestamp(epoch, tz=timezone.utc)) if epoch is not None else None
    market_state = meta.get("marketState") if isinstance(meta.get("marketState"), str) else None
    market_closed = (market_state != "REGULAR") if market_state is not None else False

    obs = {
        **base,
        "ok": price is not None,
        "httpStatus": http_status,
        "symbol": meta.get("symbol") or symbol,
        "currency": meta.get("currency"),
        "exchange": meta.get("fullExchangeName") or meta.get("exchangeName"),
        "marketState": market_state,
        "marketClosed": market_closed,
        "quotedAt": quoted_at,
        "price": price,
        "previousClose": prev_close,
        "change": change,
        "changePercent": change_pct,
    }
    if price is None:
        obs.update(errorKind="provider_malformed_response", error="meta.regularMarketPrice missing or non-finite")
    return obs


def assess_freshness(
    quoted_at_iso: str | None,
    market_closed: bool | None,
    market_state: str | None,
    observed_at: datetime,
    max_regular_age_minutes: float,
    max_closed_age_hours: float,
) -> dict:
    dt = parse_iso_utc(quoted_at_iso)
    if dt is None:
        return {
            "status": "missing_timestamp",
            "isFresh": False,
            "marketState": market_state,
            "marketClosed": market_closed,
            "quotedAt": quoted_at_iso,
            "quoteAgeSeconds": None,
            "maxAllowedAgeSeconds": None,
        }
    age_secs = (observed_at - dt).total_seconds()
    if age_secs < -MAX_FUTURE_SKEW_SECS:
        return {
            "status": "future_timestamp",
            "isFresh": False,
            "marketState": market_state,
            "marketClosed": market_closed,
            "quotedAt": iso_utc(dt),
            "quoteAgeSeconds": round(age_secs, 3),
            "maxAllowedAgeSeconds": None,
        }
    max_allowed = max_closed_age_hours * 3600.0 if market_closed else max_regular_age_minutes * 60.0
    fresh_label = "fresh_market_closed" if market_closed else "fresh_live"
    is_fresh = age_secs <= max_allowed
    return {
        "status": fresh_label if is_fresh else "stale",
        "isFresh": is_fresh,
        "marketState": market_state,
        "marketClosed": market_closed,
        "quotedAt": iso_utc(dt),
        "quoteAgeSeconds": round(age_secs, 3),
        "maxAllowedAgeSeconds": round(max_allowed, 3),
    }


def verify_internal_quote(label: str, quote: dict) -> list[str]:
    """Verify a daemon quote's own timestamp and internal price/change arithmetic."""
    errs: list[str] = []
    price = quote.get("price")
    if not is_finite(price):
        return [f"{label}: daemon quote missing finite price"]
    if parse_iso_utc(quote.get("quotedAt")) is None:
        errs.append(f"{label}: daemon quote missing or invalid quotedAt")
    prev_close = quote.get("previousClose")
    if is_finite(prev_close) and float(prev_close) != 0.0:
        exp_chg = float(price) - float(prev_close)
        exp_pct = exp_chg / float(prev_close) * 100.0
        if not close(quote.get("change"), exp_chg):
            errs.append(f"{label}: internal change mismatch: daemon={quote.get('change')} expected={exp_chg}")
        if not close(quote.get("changePercent"), exp_pct):
            errs.append(f"{label}: internal changePercent mismatch: daemon={quote.get('changePercent')} expected={exp_pct}")
    return errs


def verify_mark_to_market(holdings: dict, holding_row: dict, quote: dict) -> tuple[dict, list[str]]:
    """Independently recompute market value and PnL from the daemon's own timestamped quote."""
    price = float(quote["price"])
    cost_basis = SYNTHETIC_ENTRY_PRICE * SYNTHETIC_SHARES
    expected_mv = price * SYNTHETIC_SHARES
    expected_u = expected_mv - cost_basis
    expected_u_pct = (price / SYNTHETIC_ENTRY_PRICE - 1.0) * 100.0

    last_px = holding_row.get("last")
    actual_mv = float(last_px) * SYNTHETIC_SHARES if is_finite(last_px) else None
    actual_u = holding_row.get("unrealized")
    actual_u_pct = holding_row.get("unrealizedPct")
    actual_net_u = holdings.get("netUnrealized")
    actual_net_r = holdings.get("netRealized")
    actual_net_pnl = holdings.get("netPnl")

    errs: list[str] = []
    checks = [
        ("holding.last", last_px, price),
        ("holding.marketValue", actual_mv, expected_mv),
        ("holding.unrealized", actual_u, expected_u),
        ("holding.unrealizedPct", actual_u_pct, expected_u_pct),
        ("holdings.netUnrealized", actual_net_u, expected_u),
        ("holdings.netRealized", actual_net_r, 0.0),
        ("holdings.netPnl", actual_net_pnl, expected_u),
    ]
    for name, actual, expected in checks:
        if not close(actual, expected):
            errs.append(f"{name}={actual} expected={expected}")
    if holding_row.get("realized") is not None:
        errs.append(f"open holding has non-null realized={holding_row.get('realized')}")
    if holdings.get("openCount") != 1:
        errs.append(f"holdings.openCount={holdings.get('openCount')} expected=1")

    summary = {
        "entryPrice": SYNTHETIC_ENTRY_PRICE,
        "shares": SYNTHETIC_SHARES,
        "costBasis": round(cost_basis, 6),
        "last": last_px,
        "expectedMarketValue": round(expected_mv, 6),
        "actualMarketValue": round(actual_mv, 6) if actual_mv is not None else None,
        "expectedUnrealized": round(expected_u, 6),
        "actualUnrealized": round(float(actual_u), 6) if is_finite(actual_u) else actual_u,
        "expectedUnrealizedPct": round(expected_u_pct, 6),
        "actualUnrealizedPct": round(float(actual_u_pct), 6) if is_finite(actual_u_pct) else actual_u_pct,
        "expectedNetPnl": round(expected_u, 6),
        "actualNetPnl": round(float(actual_net_pnl), 6) if is_finite(actual_net_pnl) else actual_net_pnl,
        "matches": not errs,
    }
    return summary, errs


def align_and_compare_quote(
    label: str,
    daemon_quote: dict,
    before: dict,
    after: dict,
    check_change_fields: bool = True,
) -> tuple[str, list[str]]:
    """Align daemon quote to bracketing independent observations by quote timestamp."""
    d_dt = parse_iso_utc(daemon_quote.get("quotedAt"))
    b_dt = parse_iso_utc(before.get("quotedAt"))
    a_dt = parse_iso_utc(after.get("quotedAt"))
    d_price = daemon_quote.get("price")
    if d_dt is None or not is_finite(d_price):
        return "unaligned", [f"{label}: daemon quote missing valid quotedAt or finite price"]

    def compare_exact(ref: dict, ref_name: str) -> list[str]:
        errs: list[str] = []
        if not close(d_price, float(ref["price"])):
            errs.append(f"{label}: price mismatch ({ref_name}): daemon={d_price} independent={ref.get('price')}")
        if check_change_fields:
            for field in ("previousClose", "change", "changePercent"):
                dv, rv = daemon_quote.get(field), ref.get(field)
                if (dv is None) != (rv is None) or (dv is not None and not close(dv, float(rv))):
                    errs.append(f"{label}: {field} mismatch ({ref_name}): daemon={dv} independent={rv}")
        return errs

    if b_dt is not None and int(d_dt.timestamp()) == int(b_dt.timestamp()):
        return "exact_before", compare_exact(before, "before")
    if a_dt is not None and int(d_dt.timestamp()) == int(a_dt.timestamp()):
        return "exact_after", compare_exact(after, "after")

    if b_dt is not None and a_dt is not None:
        lo_t, hi_t = min(b_dt.timestamp(), a_dt.timestamp()), max(b_dt.timestamp(), a_dt.timestamp())
        if lo_t <= d_dt.timestamp() <= hi_t and (hi_t - lo_t) <= MAX_BRACKET_WINDOW_SECS:
            b_price, a_price = float(before["price"]), float(after["price"])
            lo_p = min(b_price, a_price) * (1.0 - BRACKET_REL_TOLERANCE)
            hi_p = max(b_price, a_price) * (1.0 + BRACKET_REL_TOLERANCE)
            errs = []
            if not (lo_p <= float(d_price) <= hi_p):
                errs.append(f"{label}: bracketed price outside band: daemon={d_price} bracket=[{b_price}, {a_price}]")
            return "bracketed", errs

    return "unaligned", [
        f"{label}: quote timestamp unaligned: daemon={daemon_quote.get('quotedAt')} "
        f"before={before.get('quotedAt')} after={after.get('quotedAt')}"
    ]


def build_synthetic_household_fixture(today: date) -> tuple[str, list[dict]]:
    rows = [
        {"date": (today - timedelta(days=120)).isoformat(), "payee": "Synthetic Archived Cafe", "amount": -19.75, "finalCategory": "dining", "in90dWindow": False},
        {"date": (today - timedelta(days=32)).isoformat(), "payee": "Synthetic Corner Grocery", "amount": -84.50, "finalCategory": "groceries", "in90dWindow": True},
        {"date": (today - timedelta(days=22)).isoformat(), "payee": "Synthetic City Electric", "amount": -120.25, "finalCategory": "utilities", "in90dWindow": True},
        {"date": (today - timedelta(days=17)).isoformat(), "payee": "Synthetic Payroll Deposit", "amount": 2500.00, "finalCategory": "income", "in90dWindow": True},
        {"date": (today - timedelta(days=12)).isoformat(), "payee": "Synthetic Corner Grocery", "amount": -65.50, "finalCategory": "groceries", "in90dWindow": True},
        {"date": (today - timedelta(days=2)).isoformat(), "payee": "Synthetic Mystery Shop", "amount": -30.00, "finalCategory": "dining", "in90dWindow": True},
    ]
    csv_lines = ["Date,Description,Amount", *(f"{r['date']},{r['payee']},{r['amount']:.2f}" for r in rows)]
    return "\n".join(csv_lines) + "\n", rows


def compute_expected_household_forecast(rows: list[dict]) -> dict:
    in_window = [r for r in rows if r["in90dWindow"]]
    dates = [date.fromisoformat(r["date"]) for r in in_window]
    days_used = max((max(dates) - min(dates)).days, 1) if dates else 90

    spend = 0.0
    by_cat: dict[str, float] = {}
    by_payee: dict[str, list[float]] = {}
    for row in in_window:
        if row["amount"] < 0.0:
            outflow = -float(row["amount"])
            spend += outflow
            by_cat[row["finalCategory"]] = by_cat.get(row["finalCategory"], 0.0) + outflow
            by_payee.setdefault(row["payee"], []).append(outflow)

    daily = spend / float(days_used)
    recurring = sorted(
        (
            {"payee": p, "typicalAmount": rust_round_cents(sum(a) / len(a)), "count": len(a)}
            for p, a in by_payee.items() if len(a) >= 2
        ),
        key=lambda item: (-item["count"], item["payee"]),
    )
    return {
        "daysUsed": days_used,
        "spend90d": rust_round_cents(spend),
        "runRate30d": rust_round_cents(daily * 30.0),
        "runRate90d": rust_round_cents(daily * 90.0),
        "byCategory": [{"category": c, "amount": rust_round_cents(a)} for c, a in sorted(by_cat.items())],
        "recurring": recurring[:12],
        "method": "trailing run-rate, not a model",
    }


def summarize_daemon_quote(quote: dict | None, quote_error: str | None) -> dict:
    err = truncate(quote_error, 200) if quote_error else None
    if not isinstance(quote, dict):
        return {"present": False, "quoteError": err}
    return {
        "present": True,
        **{k: quote.get(k) for k in ("symbol", "currency", "exchange", "price", "previousClose", "change", "changePercent", "quotedAt", "marketClosed")},
        "quoteError": err,
    }


def reconcile_market(
    symbol: str,
    position_id: str,
    board: dict,
    board_observed_at: datetime,
    ind_before: dict,
    ind_after: dict,
    max_regular_age_minutes: float,
    max_closed_age_hours: float,
    add_failure,
) -> dict:
    holdings = board.get("holdings", {})
    holding_row = next((r for r in holdings.get("rows", []) if r.get("id") == position_id), None)
    watch_row = next((r for r in board.get("watchlist", []) if r.get("symbol") == symbol), None)
    h_quote = holding_row.get("quote") if holding_row else None
    w_quote = watch_row.get("quote") if watch_row else None
    h_err = holding_row.get("quoteError") if holding_row else None
    w_err = watch_row.get("quoteError") if watch_row else None

    mismatches: list[str] = []
    if holding_row is None:
        mismatches.append(f"synthetic holding position {position_id} missing from board")
    if watch_row is None:
        mismatches.append(f"synthetic watchlist symbol {symbol} missing from board")

    ind_ok = ind_before["ok"] and ind_after["ok"]
    h_ok = isinstance(h_quote, dict) and is_finite(h_quote.get("price"))
    w_ok = isinstance(w_quote, dict) and is_finite(w_quote.get("price"))
    daemon_ok = h_ok and w_ok

    # Always recompute and verify daemon freshness, quote arithmetic, and mark-to-market
    # from the daemon's own timestamped quote, even if external reference requests refused.
    fresh_daemon = (
        assess_freshness(
            h_quote.get("quotedAt"),
            h_quote.get("marketClosed"),
            ind_after.get("marketState"),
            board_observed_at,
            max_regular_age_minutes,
            max_closed_age_hours,
        )
        if h_ok else None
    )
    fresh_watch = (
        assess_freshness(
            w_quote.get("quotedAt"),
            w_quote.get("marketClosed"),
            ind_after.get("marketState"),
            board_observed_at,
            max_regular_age_minutes,
            max_closed_age_hours,
        )
        if w_ok else None
    )
    internal_errs: list[str] = []
    mtm = None
    if holding_row is not None and h_ok:
        internal_errs.extend(verify_internal_quote("holding", h_quote))
        mtm, mtm_errs = verify_mark_to_market(holdings, holding_row, h_quote)
        internal_errs.extend(mtm_errs)
    if w_ok:
        internal_errs.extend(verify_internal_quote("watchlist", w_quote))

    daemon_fresh = bool(fresh_daemon and fresh_daemon["isFresh"] and (fresh_watch is None or fresh_watch["isFresh"]))
    if not daemon_ok:
        internal_status = "fail"
    elif internal_errs:
        internal_status = "fail"
    elif not daemon_fresh:
        internal_status = "stale_data"
    else:
        internal_status = "pass"

    timestamp_alignment = "unavailable"
    external_confirmation = "unavailable"

    if mismatches:
        status = "reconciliation_mismatch"
    elif not daemon_ok:
        if ind_ok:
            status = "daemon_quote_failure"
            detail = h_err or w_err or "daemon returned quote without price"
            mismatches.append(f"daemon quote failed while independent Yahoo succeeded: {detail}")
        else:
            status = "provider_refusal_or_outage"
            detail = ind_before.get("error") or ind_after.get("error") or "unknown error"
            mismatches.append(f"independent Yahoo fetch failed: {detail}")
    elif internal_errs:
        status = "reconciliation_mismatch"
        mismatches.extend(internal_errs[:10])
    elif not daemon_fresh:
        status = "stale_data"
        mismatches.append(
            f"daemon quote is not fresh: holding={fresh_daemon['status']} (age={fresh_daemon['quoteAgeSeconds']}s)"
            + (f" watchlist={fresh_watch['status']} (age={fresh_watch['quoteAgeSeconds']}s)" if fresh_watch else "")
        )
    elif not ind_ok:
        status = "provider_refusal_or_outage"
        detail = ind_before.get("error") or ind_after.get("error") or "unknown error"
        mismatches.append(f"external confirmation unavailable (independent Yahoo fetch failed): {detail}")
    else:
        fresh_ind = assess_freshness(
            ind_after.get("quotedAt"),
            ind_after.get("marketClosed"),
            ind_after.get("marketState"),
            board_observed_at,
            max_regular_age_minutes,
            max_closed_age_hours,
        )
        h_align, h_cmp_errs = align_and_compare_quote("holding", h_quote, ind_before, ind_after)
        w_align, w_cmp_errs = align_and_compare_quote("watchlist", w_quote, ind_before, ind_after)
        timestamp_alignment = h_align if h_align == w_align else f"{h_align}/{w_align}"
        cmp_errs = h_cmp_errs + w_cmp_errs
        if not fresh_ind["isFresh"]:
            status = "stale_data"
            external_confirmation = "stale_data"
            mismatches.append(f"independent quote is not fresh: {fresh_ind['status']} (age={fresh_ind['quoteAgeSeconds']}s)")
        elif h_align == "unaligned" or w_align == "unaligned":
            status = "timestamp_mismatch"
            external_confirmation = "mismatch"
            mismatches.extend(cmp_errs[:10])
        elif cmp_errs:
            status = "reconciliation_mismatch"
            external_confirmation = "mismatch"
            mismatches.extend(cmp_errs[:10])
        else:
            status = "pass"
            external_confirmation = "verified"

    for msg in mismatches[:10]:
        add_failure(f"market: {msg}")

    return {
        "symbol": symbol,
        "status": status,
        "internalVerification": internal_status,
        "externalConfirmation": external_confirmation,
        "timestampAlignment": timestamp_alignment,
        "freshness": fresh_daemon,
        "watchlistFreshness": fresh_watch,
        "independentBefore": ind_before,
        "independentAfter": ind_after,
        "daemonHoldingQuote": summarize_daemon_quote(h_quote, h_err),
        "daemonWatchlistQuote": summarize_daemon_quote(w_quote, w_err),
        "markToMarket": mtm,
        "mismatches": mismatches,
    }


def reconcile_fx(
    base: str,
    token: str,
    fx_quote: str | None,
    max_regular_age_minutes: float,
    max_closed_age_hours: float,
    add_failure,
) -> dict:
    mismatches: list[str] = []
    st_id, id_fx = request(base, "/api/finance/fx?base=USD&quote=USD", token, timeout=20)
    identity_ok = (
        st_id == 200
        and isinstance(id_fx, dict)
        and id_fx.get("base") == "USD"
        and id_fx.get("rates") == {"USD": 1.0}
        and id_fx.get("asOf") is None
        and id_fx.get("source") == "identity"
    )
    if not identity_ok:
        msg = f"USD identity FX failed: HTTP {st_id}"
        mismatches.append(msg)
        add_failure(f"FX: {msg}")

    result = {
        "identityUsdStatus": "pass" if identity_ok else "fail",
        "pair": f"USD/{fx_quote}" if fx_quote else None,
        "status": "skipped",
        "externalConfirmation": "skipped",
        "timestampAlignment": "unavailable",
        "mismatches": mismatches,
    }
    if not fx_quote:
        return result

    fx_sym = f"{fx_quote}=X"
    fx_before = fetch_yahoo_chart_quote(fx_sym)
    fx_observed_at = utc_now()
    st_fx, fx_payload = request(base, f"/api/finance/fx?base=USD&quote={urllib.parse.quote(fx_quote)}", token, timeout=30)
    fx_after = fetch_yahoo_chart_quote(fx_sym)

    ind_ok = fx_before["ok"] and fx_after["ok"]
    daemon_ok = st_fx == 200 and isinstance(fx_payload, dict)
    rate = fx_payload.get("rates", {}).get(fx_quote) if daemon_ok else None
    as_of = fx_payload.get("asOf") if daemon_ok else None
    source = fx_payload.get("source") if daemon_ok else None

    fx_fresh = (
        assess_freshness(as_of, fx_after.get("marketClosed"), fx_after.get("marketState"), fx_observed_at, max_regular_age_minutes, max_closed_age_hours)
        if daemon_ok else None
    )
    internal_errs: list[str] = []
    if daemon_ok:
        if not is_finite(rate) or float(rate) <= 0.0:
            internal_errs.append(f"invalid daemon FX rate={rate}")
        if source != f"yahoo:{fx_sym}":
            internal_errs.append(f"fx source={source} expected=yahoo:{fx_sym}")

    result.update(
        daemonRate=rate,
        independentRate=fx_after.get("price"),
        asOf=as_of,
        source=source,
        freshness=fx_fresh,
        externalConfirmation="unavailable",
    )

    if not daemon_ok:
        if ind_ok:
            result["status"] = "daemon_quote_failure"
            mismatches.append(f"daemon /api/finance/fx returned HTTP {st_fx} while independent Yahoo succeeded")
        else:
            result["status"] = "provider_refusal_or_outage"
            err = fx_before.get("error") or fx_after.get("error") or "unknown error"
            mismatches.append(f"independent FX Yahoo fetch failed ({fx_sym}): {err}")
    elif internal_errs:
        result["status"] = "reconciliation_mismatch"
        mismatches.extend(internal_errs)
    elif fx_fresh and not fx_fresh["isFresh"]:
        result["status"] = "stale_data"
        mismatches.append(f"FX quote is not fresh: {fx_fresh['status']} (age={fx_fresh['quoteAgeSeconds']}s)")
    elif not ind_ok:
        result["status"] = "provider_refusal_or_outage"
        err = fx_before.get("error") or fx_after.get("error") or "unknown error"
        mismatches.append(f"external FX confirmation unavailable ({fx_sym}): {err}")
    else:
        fx_align, fx_errs = align_and_compare_quote(f"fx:{fx_sym}", {"price": rate, "quotedAt": as_of}, fx_before, fx_after, check_change_fields=False)
        result["timestampAlignment"] = fx_align
        if fx_align == "unaligned":
            result["status"] = "timestamp_mismatch"
            result["externalConfirmation"] = "mismatch"
            mismatches.extend(fx_errs[:10])
        elif fx_errs:
            result["status"] = "reconciliation_mismatch"
            result["externalConfirmation"] = "mismatch"
            mismatches.extend(fx_errs[:10])
        else:
            result["status"] = "pass"
            result["externalConfirmation"] = "verified"

    for msg in mismatches[1 if not identity_ok else 0 :]:
        add_failure(f"FX: {msg}")
    return result


def start_isolated_daemon(daemon: Path, dylibs: Path, root: Path, daemon_port: int):
    profile, home = root / "profile", root / "home"
    profile.mkdir()
    home.mkdir()
    (profile / "config.yaml").write_text("strix_enabled: false\npicker_enabled: false\npolybot_enabled: false\n", encoding="utf-8")

    use_sandbox = sys.platform == "darwin" and Path("/usr/bin/sandbox-exec").is_file()
    env = {
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
        "HOME": str(home),
        "TMPDIR": str(root),
        "PERMAGENT_PATH_ROOT": str(profile),
        "PERMAGENT_DISABLE_KEYRING": "1",
        "GOOSE_TELEMETRY_ENABLED": "false",
        "NO_PROXY": "localhost,127.0.0.1,::1",
    }
    if use_sandbox:
        policy = root / "finance-readonly-market.sb"
        policy.write_text(
            f'(version 1)\n(deny default)\n(allow file-read*)\n'
            f'(deny file-read* (subpath "{Path.home() / ".permagent"}"))\n'
            f'(allow file-write* (subpath "{root}") (literal "/dev/null"))\n'
            f'(allow process-fork)\n(allow process-exec*)\n(allow signal)\n(allow sysctl-read)\n'
            f'(allow mach-lookup)\n'
            f'(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))\n'
            f'(allow network-bind (local ip "localhost:{daemon_port}"))\n'
            f'(allow network-inbound (local ip "localhost:{daemon_port}"))\n'
            f'(allow network-outbound (remote ip "localhost:{daemon_port}"))\n'
            f'(allow network-outbound (literal "/private/var/run/mDNSResponder"))\n'
            f'(allow network-outbound (remote tcp "*:443"))\n'
            f'(allow network-outbound (remote udp "*:53"))\n'
            f'(allow network-outbound (remote tcp "*:53"))\n',
            encoding="utf-8",
        )
        cmd = ["/usr/bin/sandbox-exec", "-f", str(policy), "/usr/bin/env", f"DYLD_LIBRARY_PATH={dylibs}", str(daemon)]
    else:
        env["DYLD_LIBRARY_PATH"] = str(dylibs)
        cmd = [str(daemon)]

    with (root / "daemon.log").open("ab") as log:
        proc = subprocess.Popen(
            [*cmd, "agent", "--host", "127.0.0.1", "--port", str(daemon_port)],
            cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
        )

    base = f"http://127.0.0.1:{daemon_port}"
    token_file = profile / "secrets" / "daemon_token.json"
    deadline = time.monotonic() + 90.0
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"isolated daemon exited early with code {proc.returncode}")
        if token_file.is_file():
            try:
                tok = json.loads(token_file.read_text(encoding="utf-8"))["token"]
                if request(base, "/status", tok, timeout=2)[0] == 200:
                    return proc, base, tok, use_sandbox
            except (OSError, urllib.error.URLError, json.JSONDecodeError, KeyError):
                pass
        time.sleep(0.25)
    stop_group(proc)
    raise RuntimeError("timed out waiting for isolated disposable daemon")


def run_acceptance(
    daemon: Path,
    dylibs: Path,
    root: Path,
    symbol: str,
    fx_quote: str | None,
    max_regular_age_minutes: float,
    max_closed_age_hours: float,
) -> tuple[int, dict]:
    started_at = utc_now()
    daemon_port = free_port()
    failures: list[str] = []

    def add_failure(msg: str) -> None:
        if len(failures) < 20:
            failures.append(truncate(msg, 240))

    endpoints = [f"{YAHOO_CHART_BASE}/{symbol}?interval=1d&range=1d"]
    if fx_quote:
        endpoints.append(f"{YAHOO_CHART_BASE}/{fx_quote}=X?interval=1d&range=1d")

    process = None
    use_sandbox = sys.platform == "darwin" and Path("/usr/bin/sandbox-exec").is_file()
    isolation: dict = {"disposableProfile": True, "installedDaemonAvoided": True, "daemonBindHost": "127.0.0.1", "daemonPort": daemon_port}
    household: dict = {"status": "not_run", "mismatches": []}
    market: dict = {"symbol": symbol, "status": "not_run", "mismatches": []}
    fx: dict = {"identityUsdStatus": "not_run", "pair": f"USD/{fx_quote}" if fx_quote else None, "status": "skipped" if not fx_quote else "not_run", "mismatches": []}

    try:
        process, base, token, use_sandbox = start_isolated_daemon(daemon, dylibs, root, daemon_port)
        today = utc_now().date()

        # 1. Synthetic watchlist + open ledger position
        st, watch_item = request(base, "/api/finance/watchlist", token, "POST", {"symbol": symbol, "label": "Synthetic Acceptance Watch", "notes": "Read-only Yahoo reconciliation probe"}, timeout=20)
        if st != 200 or not isinstance(watch_item, dict) or watch_item.get("symbol") != symbol:
            raise RuntimeError(f"POST /api/finance/watchlist failed: HTTP {st}")

        st, pos_item = request(
            base, "/api/finance/positions", token, "POST",
            {"symbol": symbol, "companyName": f"Synthetic {symbol} Lot", "entryDate": (today - timedelta(days=30)).isoformat(), "entryPrice": SYNTHETIC_ENTRY_PRICE, "shares": SYNTHETIC_SHARES, "notes": "Synthetic acceptance ledger position"},
            timeout=20,
        )
        if st != 200 or not isinstance(pos_item, dict) or not pos_item.get("id"):
            raise RuntimeError(f"POST /api/finance/positions failed: HTTP {st}")
        position_id = pos_item["id"]

        # 2. Synthetic 6-row household CSV ingest + dedup + recategorize
        csv_text, fixture_rows = build_synthetic_household_fixture(today)
        st1, ingest1 = upload_csv(base, token, "synthetic-household-statement.csv", csv_text)
        st2, ingest2 = upload_csv(base, token, "synthetic-household-statement.csv", csv_text)
        if st1 != 200 or not isinstance(ingest1, dict) or st2 != 200 or not isinstance(ingest2, dict):
            raise RuntimeError(f"POST /api/finance/statements failed: HTTP {st1}/{st2}")

        hh_mismatches: list[str] = []
        if ingest1.get("parsed") != len(fixture_rows) or ingest1.get("inserted") != len(fixture_rows):
            hh_mismatches.append(f"statement ingest count mismatch: parsed={ingest1.get('parsed')} inserted={ingest1.get('inserted')} expected={len(fixture_rows)}")
        if ingest1.get("ocrUsed") is not False:
            hh_mismatches.append(f"CSV statement unexpectedly used OCR: {ingest1.get('ocrUsed')}")
        if ingest2.get("inserted") != 0:
            hh_mismatches.append(f"duplicate statement upload not deduplicated: inserted={ingest2.get('inserted')}")

        st_pre, pre_board = request(base, "/api/finance", token, timeout=60)
        if st_pre != 200 or not isinstance(pre_board, dict):
            raise RuntimeError(f"initial GET /api/finance failed: HTTP {st_pre}")

        recat_ok = False
        mystery_txn = next((t for t in pre_board.get("household", {}).get("recent", []) if t.get("payee") == "Synthetic Mystery Shop"), None)
        if mystery_txn is None:
            hh_mismatches.append("Synthetic Mystery Shop transaction missing from household.recent")
        else:
            if mystery_txn.get("category") != "uncategorized":
                hh_mismatches.append(f"Synthetic Mystery Shop initial category={mystery_txn.get('category')} expected=uncategorized")
            st_recat, _ = request(base, f"/api/finance/transactions/{urllib.parse.quote(mystery_txn['id'])}", token, "PATCH", {"category": "dining"}, timeout=20)
            if st_recat == 204:
                recat_ok = True
            else:
                hh_mismatches.append(f"PATCH /api/finance/transactions returned HTTP {st_recat}")

        # 3. Bracketed GET /api/finance
        ind_before = fetch_yahoo_chart_quote(symbol)
        board_observed_at = utc_now()
        st_board, board = request(base, "/api/finance", token, timeout=60)
        ind_after = fetch_yahoo_chart_quote(symbol)
        if st_board != 200 or not isinstance(board, dict):
            raise RuntimeError(f"GET /api/finance failed: HTTP {st_board}")

        # 4. Isolation checks
        isolation.update(
            pickerEnabled=board.get("pickerEnabled"),
            polybotEnabled=board.get("polybotEnabled"),
            holdingsSource=board.get("holdings", {}).get("source"),
            fundamentalsConfigured=board.get("fundamentalsConfigured"),
        )
        expected_iso = {"pickerEnabled": False, "polybotEnabled": False, "holdingsSource": "ledger", "fundamentalsConfigured": False}
        isolation_ok = all(isolation[k] == v for k, v in expected_iso.items())
        for k, v in expected_iso.items():
            if isolation[k] != v:
                add_failure(f"isolation check failed: {k}={isolation[k]} expected={v}")

        # 5. Durable household readback & forecast verification
        actual_hh = board.get("household", {})
        actual_recent = actual_hh.get("recent", [])
        actual_forecast = actual_hh.get("forecast", {})
        expected_forecast = compute_expected_household_forecast(fixture_rows)

        if len(actual_recent) != len(fixture_rows):
            hh_mismatches.append(f"household.recent count={len(actual_recent)} expected={len(fixture_rows)}")
        else:
            recat_row = next((t for t in actual_recent if t.get("payee") == "Synthetic Mystery Shop"), None)
            if not recat_row or recat_row.get("category") != "dining":
                hh_mismatches.append(f"recategorized transaction did not persist as dining: {recat_row and recat_row.get('category')}")

        for key in ("daysUsed", "spend90d", "runRate30d", "runRate90d", "method"):
            av, ev = actual_forecast.get(key), expected_forecast[key]
            if (isinstance(ev, float) and not close(av, ev)) or (not isinstance(ev, float) and av != ev):
                hh_mismatches.append(f"forecast.{key}: actual={av} expected={ev}")
        for key in ("byCategory", "recurring"):
            if actual_forecast.get(key) != expected_forecast[key]:
                hh_mismatches.append(f"forecast.{key} mismatch: actual={actual_forecast.get(key)} expected={expected_forecast[key]}")

        household = {
            "status": "pass" if not hh_mismatches else "fail",
            "statementIngest": {"parsed": ingest1.get("parsed"), "inserted": ingest1.get("inserted"), "duplicateInserted": ingest2.get("inserted"), "ocrUsed": ingest1.get("ocrUsed")},
            "recategorizeVerified": recat_ok,
            "expectedForecast": expected_forecast,
            "actualForecast": actual_forecast,
            "mismatches": hh_mismatches,
        }
        for msg in hh_mismatches:
            add_failure(f"household: {msg}")

        # 6. Market & FX reconciliation
        market = reconcile_market(symbol, position_id, board, board_observed_at, ind_before, ind_after, max_regular_age_minutes, max_closed_age_hours, add_failure)
        fx = reconcile_fx(base, token, fx_quote, max_regular_age_minutes, max_closed_age_hours, add_failure)

        # 7. Overall verdict
        statuses = [market["status"]] + ([fx["status"]] if fx_quote else [])
        hard_fail = (
            household["status"] != "pass"
            or fx["identityUsdStatus"] != "pass"
            or not isolation_ok
            or any(s in {"daemon_quote_failure", "reconciliation_mismatch", "timestamp_mismatch", "not_run"} for s in statuses)
        )
        if hard_fail:
            verdict, live_ok, exit_code = "failed_reconciliation", False, EXIT_RECONCILIATION_FAILURE
        elif any(s == "stale_data" for s in statuses):
            verdict, live_ok, exit_code = "failed_stale_data", False, EXIT_STALE_DATA
        elif any(s == "provider_refusal_or_outage" for s in statuses):
            verdict, live_ok, exit_code = "blocked_provider_refusal_or_outage", False, EXIT_PROVIDER_BLOCKED
        elif all(s == "pass" for s in statuses) and not failures:
            verdict, live_ok, exit_code = "pass", True, EXIT_PASS
        else:
            verdict, live_ok, exit_code = "failed_reconciliation", False, EXIT_RECONCILIATION_FAILURE
    except Exception as exc:
        add_failure(f"harness error: {exc}")
        verdict, live_ok, exit_code = "failed_reconciliation", False, EXIT_RECONCILIATION_FAILURE
    finally:
        stop_group(process)

    receipt = {
        "harness": "finance-market-reconciliation",
        "verdict": verdict,
        "liveMarketVerified": live_ok,
        "scope": {
            "testsBoardRoutes": True,
            "testsModelRole": False,
            "externalAccess": "read_only_public_yahoo_chart",
            "privateDataOrCredentialsUsed": False,
            "brokerageOrTradingTouched": False,
            "pickerOrPolybotEnabled": False,
        },
        "provenance": {
            "candidateDaemon": str(daemon),
            "candidateDaemonSha256": sha_file(daemon),
            "dylibs": str(dylibs),
            "platform": sys.platform,
            "sandboxed": use_sandbox,
            "startedAtUtc": iso_utc(started_at),
            "finishedAtUtc": iso_utc(utc_now()),
            "provider": "yahoo_finance_chart",
            "providerEndpoints": endpoints,
        },
        "isolation": isolation,
        "household": household,
        "marketReconciliation": market,
        "fxReconciliation": fx,
        "failures": failures,
    }
    return exit_code, receipt


def main() -> int:
    parser = argparse.ArgumentParser(description="Focused Finance & Household acceptance harness with Yahoo reconciliation.")
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--dylibs", required=True, type=Path)
    parser.add_argument("--symbol", default="AAPL")
    parser.add_argument("--fx-quote", default="CAD")
    parser.add_argument("--max-regular-age-minutes", type=float, default=45.0)
    parser.add_argument("--max-closed-age-hours", type=float, default=120.0)
    args = parser.parse_args()

    symbol = args.symbol.strip().upper()
    fx_raw = args.fx_quote.strip().upper()
    fx_quote = fx_raw or None
    daemon, dylibs = args.daemon.resolve(), args.dylibs.resolve()

    errors = [
        msg for cond, msg in [
            (not SYMBOL_RE.match(symbol), f"invalid ticker symbol: {args.symbol!r}"),
            (fx_quote is not None and (not CURRENCY_RE.match(fx_quote) or fx_quote == "USD"), f"invalid --fx-quote: {args.fx_quote!r}"),
            (not daemon.is_file(), f"daemon binary not found: {daemon}"),
            (not dylibs.is_dir(), f"dylibs directory not found: {dylibs}"),
        ] if cond
    ]
    if errors:
        print(json.dumps({"harness": "finance-market-reconciliation", "verdict": "failed_reconciliation", "failures": errors}, indent=2))
        return EXIT_RECONCILIATION_FAILURE

    temp_base = "/private/tmp" if Path("/private/tmp").is_dir() else None
    with tempfile.TemporaryDirectory(prefix="permagent-finance-reconcile-", dir=temp_base) as temp:
        exit_code, receipt = run_acceptance(daemon, dylibs, Path(temp), symbol, fx_quote, args.max_regular_age_minutes, args.max_closed_age_hours)
    print(json.dumps(receipt, indent=2))
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
