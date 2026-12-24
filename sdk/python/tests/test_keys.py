import pytest

from tern_sdk.keys import Key, KeyDecoder

SEQ = b"\x1bOM\x1bOM"


def decode(data: bytes) -> list[Key]:
    decoder = KeyDecoder()
    return decoder.feed(data) + decoder.flush()


@pytest.mark.parametrize("split", range(len(SEQ) + 1))
def test_ss3_keypad_enter_across_splits(split: int) -> None:
    decoder = KeyDecoder()
    got = decoder.feed(SEQ[:split]) + decoder.feed(SEQ[split:]) + decoder.flush()
    assert got == [Key("enter"), Key("enter")]


def test_ss3_keypad_enter_with_alt_and_neighbors() -> None:
    assert decode(b"\x1b\x1bOMa") == [Key("enter", alt=True), Key("a", "a")]


def test_ss3_keypad_enter_recovers_after_incomplete_flush() -> None:
    decoder = KeyDecoder()
    assert decoder.feed(b"\x1bO") == []
    assert decoder.flush() == []
    assert decoder.feed(SEQ) == [Key("enter"), Key("enter")]

    held = KeyDecoder()
    assert held.feed(b"\x1bO") == []
    assert held.feed(b"M") == [Key("enter")]


def test_csi_m_and_ss3_f1_are_unchanged() -> None:
    assert decode(b"\x1b[M") == []
    assert decode(b"\x1bOP") == [Key("f1")]
