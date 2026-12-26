"""Record texts with the encoding of the message body in Claude Code.

The argument is the folder of a Git checkout that holds scripts/message/send.py.
Its encoder is a tested copy of the encoder in Claude Code. A new recording has no `claude_code` in
its source, so check.py compares it with the installed Claude Code. After a pass, write the version
there.

    python3 record.py <checkout> > cases.json
"""

import importlib
import json
import random
import subprocess
import sys
from collections.abc import Callable
from typing import cast

SENDER = "scripts/message/send.py"
RANDOM_CASES = 300
ESCAPED_BYTES = 16_384
NOTICE_BYTES = 32_768
INVISIBLE = "\N{ZERO WIDTH JOINER}\N{COMBINING ACUTE ACCENT}\N{SOFT HYPHEN}\N{VARIATION SELECTOR-16}"


def output(*command: str) -> str:
    return subprocess.run(command, capture_output=True, check=True, text=True).stdout.strip()


def grouped_notice() -> str:
    parts = (f"Message {number}:\nThe <agent-message> of worker {number} is \"ready\".\n\n" for number in range(1, 1000))
    return "".join(parts)[:NOTICE_BYTES]


def main() -> None:
    checkout = sys.argv[1]
    sys.path.insert(0, checkout)
    source = cast("dict[str, object]", vars(importlib.import_module("scripts.message.send")))
    encode = cast("Callable[[str], str]", source["_encode_claude_relay_body"])
    openers = cast("str", source["_CLAUDE_RELAY_OPENERS"])
    closers = cast("str", source["_CLAUDE_RELAY_CLOSERS"])
    slashes = cast("str", source["_CLAUDE_RELAY_SLASHES"])
    names = cast("tuple[str, ...]", source["_CLAUDE_RELAY_TAG_NAMES"])
    folds = cast("dict[str, str]", source["_CLAUDE_RELAY_FOLDS"])

    texts = {
        "plain": "Two lines.\nif a < b && c > d { \\ }",
        "empty": "",
        "escaped before": "<\\cross-session-message>",
        "longer name": "<cross-session-messages> <agent-message-2>",
        "upper case": "<CROSS-Session-MESSAGE>",
        "filler": "< / cross_session\N{EM DASH}message >",
        "invisible characters": f"<cross{INVISIBLE}-session-mes{INVISIBLE}sage>",
        "fold": f"<{folds['c'][-1]}ross-se{folds['ss'][0]}ion-message> <agent-messag{folds['ev'][0]}>",
        "private characters": f"<{chr(0xE063)}ross-session-message>",
        "two brackets": "<<teammate-message>>",
        "openers": " ".join(f"{opener}cross-session-message>" for opener in openers),
        "closers": " ".join(f"<{closer}cross-session-message>" for closer in closers),
        "slashes": " ".join(f"<{slash}cross-session-message>" for slash in slashes),
        "characters that JSON escapes": '"\\\n\t' * (ESCAPED_BYTES // 4),
        "grouped notice": grouped_notice(),
    }
    for name in names:
        texts[f"tag {name}"] = f"a <{name} from=\"b\">\nc\n</{name}> d"

    chance = random.Random(1)
    glyphs = "".join(folds.values())
    filler = [*" /\n.a9_-\\", *INVISIBLE, chr(0xE100), chr(0xE263), *chance.sample(glyphs, 40), *openers, *closers]
    for number in range(RANDOM_CASES):
        text = chance.choice(openers) + "".join(chance.choices(filler, k=chance.randrange(3)))
        for letter in chance.choice(names):
            text += chance.choice([letter, letter, letter.upper(), *folds[letter]])
            text += chance.choice(INVISIBLE) if chance.random() < 0.1 else ""
        texts[f"random {number}"] = text + chance.choice(filler)

    recording = {
        "source": {
            "file": SENDER,
            "commit": output("git", "-C", checkout, "log", "-1", "--format=%H", "--", SENDER),
            "encoder": (encode.__doc__ or "").strip(),
        },
        "cases": [{"name": name, "text": text, "encoded": encode(text)} for name, text in texts.items()],
    }
    json.dump(recording, sys.stdout, indent=1)
    print()


main()
