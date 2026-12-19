"""Restore the ledger for the reservation test."""

import os
from pathlib import Path
import sys

sys.path.insert(0, os.environ["CARGO_STYLE_FIXED_SUPPORT"])
from fixed import restore

restore(Path(sys.argv[1]).parent, "ledger_read/oracle")
