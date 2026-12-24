package tern

import (
	"reflect"
	"testing"
)

func TestKeyDecoderKittyBackspaceAndFunctionKeys(t *testing.T) {
	cases := []struct {
		name  string
		input string
		want  []Key
	}{
		{"kitty backspace", "\x1b[8u\x1b[127u", []Key{{Name: "backspace"}, {Name: "backspace"}}},
		{"ctrl kitty backspace", "\x1b[8;5u", []Key{{Name: "backspace", Ctrl: true}}},
		{"kitty backspace alternate code", "\x1b[8:127u", []Key{{Name: "backspace"}}},
		{"tilde function keys", "\x1b[24~\x1b[25~\x1b[26~\x1b[28~\x1b[29~\x1b[31~\x1b[32~\x1b[33~\x1b[34~", []Key{
			{Name: "f12"}, {Name: "f13"}, {Name: "f14"}, {Name: "f15"}, {Name: "menu"},
			{Name: "f17"}, {Name: "f18"}, {Name: "f19"}, {Name: "f20"},
		}},
		{"modified F13", "\x1b[25;5~", []Key{{Name: "f13", Ctrl: true}}},
		{"unmapped tilde gaps", "\x1b[27~\x1b[30~\x1b[16~", nil},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			for split := range len(c.input) + 1 {
				var d KeyDecoder
				got := d.Feed([]byte(c.input[:split]))
				got = append(got, d.Feed([]byte(c.input[split:]))...)
				got = append(got, d.Flush()...)
				if !reflect.DeepEqual(got, c.want) {
					t.Fatalf("split %d: got %+v, want %+v", split, got, c.want)
				}
			}
		})
	}
}
