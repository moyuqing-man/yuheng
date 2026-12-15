"""meshforge CLI 启动器：python scripts/mf.py <command> ..."""

from __future__ import annotations

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from mf.cli import main  # noqa: E402

if __name__ == "__main__":
    main()