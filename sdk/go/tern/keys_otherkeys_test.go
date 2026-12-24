package tern

import (
	"reflect"
	"testing"
)

func TestModifyOtherKeysSequences(t *testing.T) {
	cases := []struct {
		name  string
		input string
		want  []Key
	}{
		{"ctrl enter", "\x1b[27;5;13~", []Key{{Name: "enter", Ctrl: true}}},
		{"shift enter", "\x1b[27;2;13~", []Key{{Name: "enter", Shift: true}}},
		{"alt enter", "\x1b[27;3;13~", []Key{{Name: "enter", Alt: true}}},
		{"ctrl tab", "\x1b[27;5;9~", []Key{{Name: "tab", Ctrl: true}}},
		{"ctrl backspace", "\x1b[27;5;127~", []Key{{Name: "backspace", Ctrl: true}}},
		{"ctrl escape", "\x1b[27;5;27~", []Key{{Name: "escape", Ctrl: true}}},
		{"ctrl digit", "\x1b[27;5;49~", []Key{{Name: "1", Ctrl: true}}},
		{"ctrl shift letter", "\x1b[27;6;65~", []Key{{Name: "a", Ctrl: true, Shift: true}}},
		{"ctrl lower letter", "\x1b[27;5;97~", []Key{{Name: "a", Ctrl: true}}},
		{"alt e acute", "\x1b[27;3;233~", []Key{{Name: "é", Alt: true}}},
		{"ctrl space", "\x1b[27;5;32~", []Key{{Name: "space", Ctrl: true}}},
		{"shift a types A", "\x1b[27;2;97~", []Key{{Name: "a", Text: "A", Shift: true}}},
		{"shift space", "\x1b[27;2;32~", []Key{{Name: "space", Text: " ", Shift: true}}},
		{"between letters", "a\x1b[27;5;13~b", []Key{{Name: "a", Text: "a"}, {Name: "enter", Ctrl: true}, {Name: "b", Text: "b"}}},
		{"modify other powerline private use", "\x1b[27;5;57504~", []Key{{Name: "\ue0a0", Ctrl: true}}},
		{"modify other alt private use", "\x1b[27;3;57504~", []Key{{Name: "\ue0a0", Alt: true}}},
		{"modify other top private use", "\x1b[27;5;63743~", []Key{{Name: "\uf8ff", Ctrl: true}}},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			var whole KeyDecoder
			got := whole.Feed([]byte(c.input))
			got = append(got, whole.Flush()...)
			if !reflect.DeepEqual(got, c.want) {
				t.Fatalf("whole = %#v, want %#v", got, c.want)
			}
			for split := 1; split < len(c.input); split++ {
				var d KeyDecoder
				got := d.Feed([]byte(c.input[:split]))
				got = append(got, d.Feed([]byte(c.input[split:]))...)
				got = append(got, d.Flush()...)
				if !reflect.DeepEqual(got, c.want) {
					t.Fatalf("split %d = %#v, want %#v", split, got, c.want)
				}
			}
		})
	}
}

func TestModifyOtherKeysDropsReleasesAndInvalidCodes(t *testing.T) {
	for _, input := range []string{
		"\x1b[27;5:3;13~",
		"\x1b[27;5~",
		"\x1b[27;5;0~",
		"\x1b[27;5;55296~",
		"\x1b[27;5;1114112~",
		"\x1b[27;5;57358~",
		"\x1b[27;5;57454~",
	} {
		var d KeyDecoder
		got := d.Feed([]byte(input))
		got = append(got, d.Flush()...)
		if len(got) != 0 {
			t.Fatalf("%q produced %#v, want none", input, got)
		}
	}
}
