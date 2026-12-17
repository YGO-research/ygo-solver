"""按指南回放莫邪对无限泡影的三条路线，输出每一步的独立快照。"""
import argparse
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
OPENING = ROOT / "data" / "examples" / "mo-ye.json"
REVEAL = [0, 4, 0, 0, 1, 0]
SYNCHRO = [0, 0, 0, 0, 0, 0, 0, 1, 0, 6, 0, 0, 0, 1, 1]
LINES = {
    "A": (REVEAL + [1] + [0] * 8, [20001443]),
    "B": (REVEAL + SYNCHRO + [1] + [0] * 8, [69248256]),
    "C": (REVEAL + SYNCHRO + [0] * 13, [69248256, 14821890]),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--exe", type=Path, required=True)
    args = parser.parse_args()
    dest = args.output.resolve()
    dest.mkdir(parents=True, exist_ok=False)
    commands = []
    for name, (choices, _) in LINES.items():
        state = OPENING
        for number, choice in enumerate(choices, start=1):
            snapshot = dest / f"{name}-{number}.json"
            commands.append(["step", str(state), str(choice), str(snapshot), "--single"])
            state = snapshot
        commands.append(["verify", str(state)])

    payload = "".join(json.dumps(args) + "\n" for args in commands).encode("utf-8")
    replies = subprocess.check_output([args.exe.resolve(), "serve"], cwd=ROOT, input=payload)
    for command, raw in zip(commands, replies.splitlines(), strict=True):
        reply = json.loads(raw)
        if not reply["ok"]:
            raise SystemExit(f"{command}: {reply['error']}")
        if command[0] != "verify":
            continue
        result = reply["result"]
        path = Path(command[1])
        name = path.stem.split("-")[0]
        choices, expected = LINES[name]
        cards = json.loads(path.read_bytes())["board"]["cards"]
        actual = [c["code"] for c in cards if c["controller"] == 0 and c["location"] in (4, 8)]
        if (not result["verified"] or "TurnEnd" not in result["stop"]
                or result["depth"] != len(choices) or sorted(actual) != sorted(expected)):
            raise SystemExit(f"Unexpected outcome for {path.name}: {result}, field={actual}")
        print(f"{name}  answers={result['depth']}  verified=true  TurnEnd  {path.name}")


if __name__ == "__main__":
    main()
