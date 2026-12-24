"""Regression tests for modifyOtherKeys, cursor reports and Alt+Escape key decoding."""

from __future__ import annotations

import pytest

from tern_sdk.keys import Key, KeyDecoder


def _decode(data: bytes, split: int | None = None) -> list[Key]:
    decoder = KeyDecoder()
    if split is None:
        out = decoder.feed(data)
    else:
        out = decoder.feed(data[:split]) + decoder.feed(data[split:])
    return out + decoder.flush()


@pytest.mark.parametrize(
    ("seq", "want"),
    [
        (b"\x1b[27;5;13~", Key("enter", ctrl=True)),
        (b"\x1b[27;2;13~", Key("enter", shift=True)),
        (b"\x1b[27;3;13~", Key("enter", alt=True)),
        (b"\x1b[27;5;9~", Key("tab", ctrl=True)),
        (b"\x1b[27;5;127~", Key("backspace", ctrl=True)),
        (b"\x1b[27;5;27~", Key("escape", ctrl=True)),
        (b"\x1b[27;5;49~", Key("1", ctrl=True)),
        (b"\x1b[27;6;65~", Key("a", ctrl=True, shift=True)),
        (b"\x1b[27;5;97~", Key("a", ctrl=True)),
        (b"\x1b[27;3;233~", Key("é", alt=True)),
        (b"\x1b[27;5;32~", Key("space", ctrl=True)),
        (b"\x1b[27;2;97~", Key("a", "A", shift=True)),
        (b"\x1b[27;2;32~", Key("space", " ", shift=True)),
        (b"\x1b[27;5;57455~", Key("\ue06f", ctrl=True)),
        (b"\x1b[27;5;57504~", Key("\ue0a0", ctrl=True)),  # Powerline branch glyph above U+E06E
        (b"\x1b[27;2;57504~", Key("\ue0a0", "\ue0a0", shift=True)),
        (b"\x1b[27;5;63743~", Key("\uf8ff", ctrl=True)),
    ],
)
def test_modify_other_keys_sequences_decode_with_all_splits(seq: bytes, want: Key) -> None:
    assert _decode(seq) == [want]
    for split in range(1, len(seq)):
        assert _decode(seq, split) == [want], f"split {split}"


@pytest.mark.parametrize(
    "seq",
    [
        b"\x1b[27;5:3;13~",  # release
        b"\x1b[27;5~",  # missing key code
        b"\x1b[27;5;0~",
        b"\x1b[27;5;55296~",  # surrogate
        b"\x1b[27;5;1114112~",  # past U+10FFFF
        b"\x1b[27;5;" + b"9" * 5000 + b"~",  # more digits than `int` takes
        b"\x1b[27;5;57358~",  # kitty private-use code, not a modifyOtherKeys code
        b"\x1b[27;5;57344~",  # U+E000, first functional private-use code
        b"\x1b[27;5;57454~",  # U+E06E, last functional private-use code
    ],
)
def test_modify_other_keys_releases_and_invalid_codes_are_dropped(seq: bytes) -> None:
    assert _decode(seq) == []


def test_cursor_position_reports_are_dropped_but_f3_is_kept() -> None:
    for report in (b"\x1b[R", b"\x1b[1;1R", b"\x1b[12;40R", b"\x1b[1;40R", b"\x1b[2;2R"):
        assert _decode(report) == []
        for split in range(1, len(report)):
            assert _decode(report, split) == []
    assert _decode(b"a\x1b[12;40Rb") == [Key("a", "a"), Key("b", "b")]
    assert _decode(b"\x1bOR") == [Key("f3")]
    assert _decode(b"\x1b[13;5~") == [Key("f3", ctrl=True)]
    assert _decode(b"\x1b[1;2R") == [Key("f3", shift=True)]  # tmux's Shift+F3


@pytest.mark.parametrize(
    ("data", "want"),
    [
        (b"\x1b\x1b", [Key("escape", alt=True)]),
        (b"\x1b\x1ba", [Key("escape", alt=True), Key("a", "a")]),
        (b"\x1b\x1b\r", [Key("escape", alt=True), Key("enter")]),
        (b"\x1b\x1b[A", [Key("up", alt=True)]),
        (b"\x1b\x1bOP", [Key("f1", alt=True)]),
        (b"\x1b\x1b[Z", [Key("tab", alt=True, shift=True)]),
        (b"\x1b\x1b[", [Key("escape", alt=True), Key("[", "[")]),
        (b"\x1b\x1bO", [Key("escape", alt=True), Key("o", "O", shift=True)]),
    ],
)
def test_alt_escape_keeps_escape_and_next_key(data: bytes, want: list[Key]) -> None:
    assert _decode(data) == want
    for split in range(1, len(data)):
        assert _decode(data, split) == want, f"split {split}"


def test_modify_other_keys_expanding_lowercase_matches_plain_input() -> None:
    # U+0130 lowercases to two code points; both encodings share one normalization rule.
    typed = _decode("İ".encode())
    assert typed == [Key("İ", "İ", shift=True)]
    plain_mok = b"\x1b[27;1;304~"
    assert _decode(plain_mok) == typed
    ctrl_mok = b"\x1b[27;5;304~"
    assert _decode(ctrl_mok) == [Key("İ", ctrl=True, shift=True)]
    for seq, want in ((plain_mok, typed), (ctrl_mok, [Key("İ", ctrl=True, shift=True)])):
        for split in range(1, len(seq)):
            assert _decode(seq, split) == want, f"split {split}"


def test_alt_escape_before_a_cut_off_sequence_types_none_of_it() -> None:
    data = b"\x1b\x1b[1;5"
    for split in range(1, len(data)):
        assert _decode(data, split) == [], f"split {split}"


def test_alt_escape_before_paste_start_initializes_paste_once() -> None:
    assert _decode(b"\x1b\x1b[200~hello\x1b[201~") == [Key("paste", "hello")]
    data = b"\x1b\x1b[200~hi\x1b[201~"
    for split in range(1, len(data)):
        assert _decode(data, split) == [Key("paste", "hi")], f"split {split}"
