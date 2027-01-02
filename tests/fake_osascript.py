#!/usr/bin/env python3
"""Stands in for macOS osascript in tests/live.sh: records each dialog (its
buttons and text, one JSON line per dialog in $FAKE_OSA_LOG) and clicks the
last button for texts containing DIALOGTEST (after $FAKE_OSA_DELAY seconds);
other dialogs "give up"."""
import json, os, re, sys

args = sys.argv[1:]
script = next((a for a in args if "display dialog" in a), "")
buttons = re.findall(r'"([^"]+)"', script.split("buttons", 1)[1].split("}", 1)[0]) if "buttons" in script else []
text = args[-1] if args else ""
with open(os.environ["FAKE_OSA_LOG"], "a") as f:
    f.write(json.dumps({"buttons": buttons, "text": text}) + "\n")
if ("DIALOGTEST" in text or os.environ.get("FAKE_OSA_YES")) and buttons:
    import time
    time.sleep(float(os.environ.get("FAKE_OSA_DELAY", "0")))
    print(buttons[-1])
