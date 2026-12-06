"""Check the Unicode version and print the executable for parity tests."""

from os import fsencode
import sys
import unicodedata

# The Rust Unicode tables use this version.
TABLE_UNICODE_VERSION = "15.1.0"


def main() -> None:
    actual = unicodedata.unidata_version
    if actual != TABLE_UNICODE_VERSION:
        sys.exit(
            f"Python parity requires Unicode {TABLE_UNICODE_VERSION}. "
            f"{sys.executable} uses Unicode {actual}. "
            "Set CLAUDE_PYTHON to a Python executable with the required Unicode version."
        )
    sys.stdout.buffer.write(fsencode(sys.executable))


if __name__ == "__main__":
    main()
