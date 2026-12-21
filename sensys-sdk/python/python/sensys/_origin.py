"""Where in the user's code something was written, for warnings and errors."""

from __future__ import annotations

import linecache
import os
import sys

_PACKAGE = os.path.dirname(os.path.abspath(__file__))


def call_site() -> dict | None:
    """The innermost frame outside this package, as a core IR origin."""
    frame = sys._getframe(1)
    while frame is not None and os.path.dirname(os.path.abspath(frame.f_code.co_filename)) == _PACKAGE:
        frame = frame.f_back
    if frame is None:
        return None
    file = frame.f_code.co_filename
    line = frame.f_lineno
    text = linecache.getline(file, line)
    return {
        "file": file,
        "line": line,
        "column": len(text) - len(text.lstrip()) + 1,
        "text": text.strip(),
    }
