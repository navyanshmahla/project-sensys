"""The runtime core's Rust tests load the context-policy example as a
compiled artifact. This keeps that file equal to what the example compiles
to. To refresh it: `SENSYS_WRITE_FIXTURES=1 pytest tests/test_runtime_fixture.py`."""

import json
import os
from pathlib import Path

from examples import context_support

FIXTURE = Path(__file__).parents[3] / "sensys-runtime" / "tests" / "fixtures" / "support.json"


def portable(value):
    """The artifact with source files named without their directory."""
    if isinstance(value, dict):
        return {k: (Path(v).name if k == "file" and isinstance(v, str) else portable(v)) for k, v in value.items()}
    if isinstance(value, list):
        return [portable(v) for v in value]
    return value


def test_the_runtime_fixture_is_the_compiled_example():
    program = context_support.program()
    program.decision_model(system="You check content handled by a support agent.")
    text = json.dumps(portable(json.loads(program.compile().to_json())), indent=1, sort_keys=True) + "\n"
    if os.environ.get("SENSYS_WRITE_FIXTURES"):
        FIXTURE.write_text(text)
    assert FIXTURE.read_text() == text
