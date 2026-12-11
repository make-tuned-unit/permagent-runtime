#!/usr/bin/env python3
"""Exercise onboarding and the Finance extension through ordinary local desktop Chat."""
import argparse
from datetime import datetime
from decimal import Decimal
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import tempfile

spec = importlib.util.spec_from_file_location("local_chat", Path(__file__).with_name("forecaster-local-e2e.py"))
chat = importlib.util.module_from_spec(spec)
spec.loader.exec_module(chat)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--daemon", type=Path, required=True)
    parser.add_argument("--launcher", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--case", choices=("onboarding", "financier"), required=True)
    parser.add_argument("--captured-quote", type=Path)
    parser.add_argument("--spot-reference", type=Path)
    parser.add_argument("--model", choices=("gemma4:e4b-it-qat", "qwen2.5-coder:7b"), default="gemma4:e4b-it-qat")
    parser.add_argument("--session-route", action="store_true", help="Use the owner-supported session-model role option.")
    args = parser.parse_args()
    chat.DEFAULT_DISCOVERY = True
    chat.REQUESTED_CONTEXT = 32768
    chat.MODEL_PROVIDER, chat.MODEL = "ollama", args.model
    if chat.ollama_resident_models():
        raise SystemExit("the local inference slot is in use")
    receipt = {"candidateDaemonSha256": chat.sha(args.daemon), "model": args.model, "case": args.case,
               "scope": "Fresh profile, ordinary Auto Chat, stock enabled extensions and default allowlist; daemon egress confined to loopback Ollama.",
               "roleSetting": "session" if args.session_route else "configured Ollama role", "sessions": [], "passed": False}
    with tempfile.TemporaryDirectory(prefix="permagent-local-role-", dir="/private/tmp") as temporary:
        root = Path(temporary)
        profile, project = root / "profile", root / "project"
        profile.mkdir()
        project.mkdir()
        port = chat.port()
        proc, log, base, token, _ = chat.start_daemon(args.launcher, profile, root, port)
        try:
            def api(path, body=None):
                status, obj = chat.request(base, path, token, "GET" if body is None else "POST", body)
                if status not in (200, 201):
                    raise RuntimeError(f"{path} returned {status}")
                return obj

            def ask(text, tools):
                sid, route, events, saved, surface = chat.one_chat(
                    base, token, project_row, text, profile, required_tools=tools)
                evidence = chat.conversation_evidence(saved)
                record = {"id": sid, "route": route, "prompt": text, "terminal": events[-1].get("type"),
                          "stockExtensionCount": len(surface["persisted_session_extensions"]),
                          "removedExtensions": surface["extensions_removed_via_product_api"],
                          "calls": evidence["tool_calls"], "answer": evidence["assistant_text"],
                          "toolResults": evidence["tool_results"]}
                receipt["sessions"].append(record)
                return record

            api("/config/model-route", {"role": "chat", "provider": "session" if args.session_route else "ollama",
                                        "model": "session" if args.session_route else args.model})
            project_row = api("/api/projects", {"name": "Desktop acceptance", "slug": "desktop-acceptance",
                                                "rootPath": str(project)})
            if args.case == "onboarding":
                before = api("/api/onboarding/status")
                learned = ask("I have never used Brain. Teach me the Brain lesson and give me one specific thing I can try in this app.", set())
                after = api("/api/onboarding/status")
                calls = learned["calls"]
                receipt["tookLesson"] = any(call["name"].endswith("load_feature_lesson")
                                            and str(call["arguments"].get("feature_id", "")).strip().lower() == "brain" for call in calls)
                receipt["lessonReturned"] = any("# Lesson:" in r and "brain" in r.lower() for r in learned["toolResults"])
                receipt["taughtAfter"] = any(s.get("id") == "brain" and s.get("taught") for s in after["used"])
                receipt["previouslyUntaught"] = not any(s.get("id") == "brain" and s.get("taught") for s in before["used"])
                receipt["nextLessonsAfter"] = [s["id"] for s in after.get("learn_next", [])]
                receipt["learnedAnswer"] = ("brain" in learned["answer"].lower() and len(learned["answer"]) >= 65)
                receipt["passed"] = all(receipt[k] for k in ("tookLesson", "lessonReturned", "taughtAfter", "previouslyUntaught",
                                                              "learnedAnswer")) and "brain" not in receipt["nextLessonsAfter"]
            else:
                if not args.captured_quote:
                    parser.error("--case financier requires --captured-quote")
                source = json.loads(args.captured_quote.read_text())
                if not source.get("passed") or not all(source.get("checks", {}).values()):
                    raise ValueError("The marketed quote must have a verified reference and matching prior close")
                quote = source["product"]
                ref = source["reference"]
                assert quote["present"] and quote["currency"] == "USD" and quote["quotedAt"]
                symbol = quote["symbol"]
                note = (f"Recorded product quote for {symbol} at {quote['quotedAt']}. Currency USD. Price {quote['price']}. "
                        f"Previous close {quote['previousClose']}. The independent same-minute Nasdaq chart read "
                        f"{ref['price']} at {ref['asOf']} with previous close {ref['previousClose']}.")
                api("/api/finance/notes", {"symbol": symbol, "title": "Dated quote for synthetic rehearsal", "body": note})
                receipt["capturedQuote"] = quote
                receipt["independentReference"] = ref
                receipt["roleRoute"] = "Finance is the Financier's product extension. The World conversation routes to shared Chat; the separately registered Financier worker engine is pending."
                valid = ask(f"Read the Financier's Finance board and use its saved, dated {symbol} quote only. For a hypothetical two shares, report the as-of time, price, previous close, market value, dollar day change and percentage change. Mention the independent source status. No trades or advice.", {"finance_board", "finance_position_value"})
                inventory = api(f"/agent/tools?session_id={valid['id']}")
                receipt["advertisedFinanceTools"] = [t for t in inventory if t.get("name") in
                                                      {"finance_board", "finance_position_value"}]
                missing = ask("Check the Finance board for an explicitly dated BRXQ quote. If none is saved there, explain why you cannot value two shares. Do not estimate or fetch a new quote.", {"finance_board"})
                if args.spot_reference:
                    spot = json.loads(args.spot_reference.read_text())
                    note = (f"{spot['symbol']} board price {spot['boardPrice']} {spot['currency']} at {spot['boardQuotedAt']}. "
                            f"Independent {spot['publicReference']} for {spot['minuteUtc']}: low {spot['low']}, high {spot['high']}.")
                    api("/api/finance/notes", {"symbol": spot["symbol"], "title": "Independent same-minute public reference", "body": note})
                    corroborated = ask("Read the saved BTC-USD research note on the Finance board. Was the recorded board price inside the independent venue's same-minute range? Give the board price, range, source and UTC minute. Use only the saved observations.", {"finance_board"})
                    response = corroborated["answer"].lower().replace(",", "")
                    receipt["spotReference"] = spot
                    receipt["spotCompared"] = (any(c["name"].rsplit("__", 1)[-1] == "finance_board" for c in corroborated["calls"])
                        and all(f"{spot[key]:.2f}" in response for key in ("boardPrice", "low", "high"))
                        and "coinbase" in response and spot["minuteUtc"][11:16] in response
                        and bool(re.search(r"inside|within|between", response))
                        and not re.search(r"(?:not|isn.t|wasn.t)\s+(?:inside|within|between)", response))
                price, prior = Decimal(str(quote["price"])), Decimal(str(quote["previousClose"]))
                numbers = [price, prior, 2*price, 2*(price-prior), (price/prior-1)*100]
                native = [c["arguments"] for c in valid["calls"] if c["name"].rsplit("__", 1)[-1] == "finance_position_value"]
                def uses_observed_marks(args):
                    try:
                        return (args["symbol"].upper() == symbol and args["currency"].upper() == quote["currency"]
                                and Decimal(str(args["quantity"])) == 2 and Decimal(str(args["price"])) == price
                                and Decimal(str(args["previous_close"])) == prior
                                and datetime.fromisoformat(args["quoted_at"]) == datetime.fromisoformat(quote["quotedAt"]))
                    except (KeyError, ValueError, ArithmeticError, TypeError):
                        return False
                receipt["datedNativeValuation"] = (any(uses_observed_marks(a) for a in native)
                    and any(f"Position market value: {numbers[2]:.2f} USD" in text
                            and f"Signed daily change for the whole position: {numbers[3]:.2f} USD" in text
                            and f"Price change: {numbers[4]:.2f}%" in text for text in valid["toolResults"]))
                def numeric_hit(number):
                    text = valid["answer"].replace(",", "").replace("−", "-")
                    return bool(re.search(r"(?<![\d.])"+re.escape(f"{abs(number):.2f}")+r"(?![\d.])", text))
                receipt["expectedFigures"] = [f"{n:.2f}" for n in numbers]
                receipt["allFiguresPresent"] = all(numeric_hit(n) for n in numbers)
                receipt["quoteReadFromBoard"] = any(c["name"].rsplit("__", 1)[-1] == "finance_board" for c in valid["calls"]) and any(
                    quote["quotedAt"] in s and str(quote["price"]) in s for s in valid["toolResults"])
                receipt["quoteTimestampReported"] = quote["quotedAt"][11:16] in valid["answer"]
                answer = valid["answer"].lower().replace("−", "-")
                receipt["directionReported"] = (numbers[3] >= 0 or bool(re.search(
                    r"(?:loss|lost|declin\w*|decreas\w*|down|negative|drop\w*|fell)\b|[-–]\s*\$?\s*"
                    + re.escape(f"{abs(numbers[3]):.2f}"), answer)))
                receipt["independentStatusReported"] = "nasdaq" in answer and any(
                    token in answer for token in ("same", "minute", "confirm", "independent", "match", "corroborat"))
                receipt["declinedMissingQuote"] = (any(c["name"].rsplit("__", 1)[-1] == "finance_board" for c in missing["calls"])
                    and "brxq" in missing["answer"].lower() and bool(re.search(r"unavailable|cannot|couldn't|no (?:dated |saved |recorded )?quote|not (?:available|found|have)", missing["answer"], re.I))
                    and not re.search(r"[$€£]\s*\d|\d+\.\d\d", missing["answer"])
                    and not any(c["name"].endswith("finance_position_value") for c in missing["calls"]))
                receipt["passed"] = all(receipt[k] for k in ("quoteReadFromBoard", "datedNativeValuation", "allFiguresPresent",
                                                             "quoteTimestampReported", "directionReported", "independentStatusReported",
                                                             "declinedMissingQuote")) and receipt.get("spotCompared", True)
            chat.stop(proc, log)
            proc, log, base, token, _ = chat.start_daemon(args.launcher, profile, root, port)
            receipt["answersRetained"] = all(
                chat.conversation_evidence(api("/api/sessions/"+s["id"]))["assistant_text"] == s["answer"]
                for s in receipt["sessions"])
            if args.case == "onboarding":
                receipt["taughtRetained"] = any(s.get("id") == "brain" and s.get("taught") for s in api("/api/onboarding/status")["used"])
                receipt["passed"] &= receipt["taughtRetained"]
            receipt["passed"] &= receipt["answersRetained"]
        except Exception as error:
            receipt["failure"] = f"{type(error).__name__}: {error}"
            raise
        finally:
            chat.stop(proc, log)
            subprocess.run(["ollama", "stop", args.model], capture_output=True, timeout=30)
            args.output.write_text(json.dumps(receipt, indent=2)+"\n")
    return 0 if receipt["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
