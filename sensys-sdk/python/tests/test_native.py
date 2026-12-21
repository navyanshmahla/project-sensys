"""The native module: the engine's JSON API, unwrapped."""

import json

import pytest

from sensys import SensysError, _native

SOURCE = """SENSYS 1
TOOL pay { ARGS { amount: number } RESULT {} }
POLICY cap { WHEN pay.PROPOSED REQUIRE event.args.amount <= 10 ON PASS ALLOW ON FAIL BLOCK }
"""


def compile_source(source=SOURCE):
    return _native.compile_source(source, "cap.sensys", "b", "1", "e")


def test_compiles_and_decides():
    artifact = json.loads(compile_source())
    assert artifact["format"] == "sensys.core.v1"
    event = {"tool": "pay", "step": 1, "timestamp": 1, "tool_call_id": "c1"}
    for amount, decision in [(10, "allow"), ("10.5", "block")]:
        result = json.loads(
            _native.evaluate(json.dumps(artifact), json.dumps({"event": {**event, "args": {"amount": amount}}}))
        )
        assert result["outputs"]["decision"] == decision


def test_errors_carry_json_with_locations():
    with pytest.raises(SensysError) as caught:
        compile_source(SOURCE.replace("event.args.amount", "event.args.amout"))
    errors = json.loads(caught.value.args[0])
    assert errors[0]["line"] == 3
    assert "did you mean" in errors[0]["rendered"]


def test_cbor_is_canonical():
    artifact = compile_source()
    assert _native.to_cbor(artifact) == _native.to_cbor(artifact)
