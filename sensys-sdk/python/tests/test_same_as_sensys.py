"""Python programs compile to exactly the core IR of their `.sensys` twins."""

from pathlib import Path

import sensys as s

from examples import docs_refunds

DOCS = Path(__file__).parents[3] / "internal" / "docs" / "sensys-examples.mdx"


def docs_source() -> str:
    text = DOCS.read_text()
    return "".join(block.split("```")[0] for block in text.split("```sensys")[1:])


def docs_loaded() -> s.Compiled:
    return s.load(docs_source(), id="docs", version="1", environment_id="test")


def test_docs_examples_compile_to_the_same_ir():
    python = docs_refunds.program().compile().without_origins()
    sensys = docs_loaded().without_origins()
    assert python.ir["rules"] == sensys.ir["rules"]
    assert python.to_json() == sensys.to_json()
    assert python.to_cbor() == sensys.to_cbor()
