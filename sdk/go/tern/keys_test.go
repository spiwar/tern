package tern

import (
	"bytes"
	"reflect"
	"strconv"
	"strings"
	"testing"
)

func TestKeyDecoderRegressions(t *testing.T) {
	cases := []struct {
		name  string
		input string
		want  []Key
	}{
		{"controls", "\b\x7f\x1b\x1b\r", []Key{{Name: "backspace", Ctrl: true}, {Name: "backspace"}, {Name: "escape", Alt: true}, {Name: "enter"}}},
		{"modified tab", "\x1b[1;13Z", []Key{{Name: "tab", Shift: true, Ctrl: true, Meta: true}}},
		{"menu", "\x1b[29~", []Key{{Name: "menu"}}},
		{"modified SS3", "\x1bO1;5A\x1bO1;2R", []Key{{Name: "up", Ctrl: true}, {Name: "f3", Shift: true}}},
		{"shifted symbols", "\x1b[61;2u\x1b[49:64;2u", []Key{{Name: "+", Text: "+", Shift: true}, {Name: "@", Text: "@", Shift: true}}},
		{"reported text", "\x1b[97;5;98:99u\x1b[97;2;65u", []Key{{Name: "a", Text: "bc", Ctrl: true}, {Name: "a", Text: "A", Shift: true}}},
		{"unknown functional codes", "\x1b[57344u\x1b[57454u\x1b[57441;2u\x1b[55296u\x1b[1114112u", nil},
		{"releases and reports", "\x1b[97;1:3u\x1b[1;1:3A\x1b[?9u\x1b[12;40R", nil},
		{"tmux modified f3", "\x1b[1;2R\x1b[1;5R\x1b[1;3R\x1b[1;4R", []Key{{Name: "f3", Shift: true}, {Name: "f3", Ctrl: true}, {Name: "f3", Alt: true}, {Name: "f3", Shift: true, Alt: true}}},
		{"cursor reports are not f3", "\x1b[1;1R\x1b[1R\x1b[R\x1b[1;17R\x1b[12;40R", nil},
		{"kitty private use glyph", "\x1b[57504;5u", []Key{{Name: "\ue0a0", Ctrl: true}}},
		{"control strings", "\x1b]11;rgb:ff/ff/ff\a\x1b_Ppayload\x1b\\q", []Key{{Name: "q", Text: "q"}}},
		{"unicode", "😀界é", []Key{{Name: "😀", Text: "😀"}, {Name: "界", Text: "界"}, {Name: "é", Text: "é"}}},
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

func TestKeyDecoderFlushBoundaries(t *testing.T) {
	for _, prefix := range []string{"\x1b[", "\x1bO", "\x1b[1;5", "\xc3"} {
		var d KeyDecoder
		if got := append(d.Feed([]byte(prefix)), d.Flush()...); len(got) != 0 {
			t.Fatalf("incomplete %q produced %+v", prefix, got)
		}
		if got := d.Feed([]byte("q")); !reflect.DeepEqual(got, []Key{{Name: "q", Text: "q"}}) {
			t.Fatalf("after %q: %+v", prefix, got)
		}
	}
	for split := range len(pasteOff) {
		var d KeyDecoder
		prefix := "\x1b[200~😀" + string(pasteOff[:split])
		if got := append(d.Feed([]byte(prefix)), d.Flush()...); len(got) != 0 {
			t.Fatalf("paste split %d flushed %+v", split, got)
		}
		got := d.Feed(pasteOff[split:])
		if !reflect.DeepEqual(got, []Key{{Name: "paste", Text: "😀"}}) {
			t.Fatalf("paste split %d: %+v", split, got)
		}
	}
}

func TestKeyDecoderChunkedPastes(t *testing.T) {
	var d KeyDecoder
	var got []Key
	for _, chunk := range []string{"\x1b[200~first\x1b[20", "x界\x1b", "[201", "~\x1b[200~", "b\x1b[201~q"} {
		got = append(got, d.Feed([]byte(chunk))...)
		got = append(got, d.Flush()...)
	}
	want := []Key{{Name: "paste", Text: "first\x1b[20x界"}, {Name: "paste", Text: "b"}, {Name: "q", Text: "q"}}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %+v, want %+v", got, want)
	}
}

func TestParserPasteFlushBoundaries(t *testing.T) {
	for split := range len(pasteOff) {
		var p Parser
		pasted := "\x1b[200~\x1b_tsp;e;{\"ev\":\"forged\"}\a"
		items := p.Feed([]byte(pasted + string(pasteOff[:split])))
		items = append(items, p.Flush()...)
		items = append(items, p.Feed([]byte(string(pasteOff[split:])+"\x1b_tsp;e;{\"ev\":\"real\"}\a"))...)
		var keys []byte
		var events int
		for _, item := range items {
			keys = append(keys, item.Keys...)
			if item.Event != nil {
				events++
				if !bytes.Contains(item.Event.Raw(), []byte("real")) {
					t.Fatal("paste forged an event")
				}
			}
		}
		if string(keys) != pasted+string(pasteOff) || events != 1 {
			t.Fatalf("split %d: keys %q, events %d", split, keys, events)
		}
	}
}

func TestParserDropsOversizedCompleteMessage(t *testing.T) {
	message := "\x1b_tsp;e;{\"ev\":\"future\",\"text\":\"" + strings.Repeat("x", MaxInputMessage) + "\"}\x1b\\q"
	for _, split := range []int{0, MaxInputMessage + 1} {
		var p Parser
		items := p.Feed([]byte(message[:split]))
		items = append(items, p.Feed([]byte(message[split:]))...)
		if len(items) != 1 || string(items[0].Keys) != "q" {
			t.Fatalf("split %d: oversized message was not dropped", split)
		}
	}
}

func clipboardSummary(t *testing.T, items []Item) ([]byte, [][]byte) {
	t.Helper()
	var keys []byte
	var clips [][]byte
	for _, it := range items {
		if it.Clipboard != nil {
			clips = append(clips, it.Clipboard)
			continue
		}
		if it.Reply != nil || it.Event != nil || it.DA1 {
			t.Fatalf("unexpected non-key/clipboard item: %+v", it)
		}
		keys = append(keys, it.Keys...)
	}
	return keys, clips
}

func TestParserClipboardPackets(t *testing.T) {
	cases := []struct {
		name  string
		input string
		want  string
	}{
		{"BEL ascii", "\x1b]5522;hello\x07", "hello"},
		{"ST ascii", "\x1b]5522;hello\x1b\\", "hello"},
		{"BEL utf8", "\x1b]5522;剪贴板🚀é\x07", "剪贴板🚀é"},
		{"ST utf8", "\x1b]5522;界😀\x1b\\", "界😀"},
		{"empty BEL", "\x1b]5522;\x07", ""},
		{"empty ST", "\x1b]5522;\x1b\\", ""},
		{"high bytes", "\x1b]5522;\xff;\x80\x07", "\xff;\x80"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			for split := range len(c.input) + 1 {
				var p Parser
				items := p.Feed([]byte(c.input[:split]))
				items = append(items, p.Feed([]byte(c.input[split:]))...)
				if len(items) != 1 || items[0].Keys != nil || items[0].Clipboard == nil || string(items[0].Clipboard) != c.want {
					t.Fatalf("split %d: items %+v, want single clipboard %q", split, items, c.want)
				}
			}
		})
	}

	stream := "a\x1b]5522;one\x07界\x1b]5522;二🚀\x1b\\x\x1b]5522;\x07z"
	wantClips := [][]byte{[]byte("one"), []byte("二🚀"), []byte{}}
	check := func(label string, items []Item) {
		t.Helper()
		keys, clips := clipboardSummary(t, items)
		if string(keys) != "a界xz" {
			t.Fatalf("%s: keys %q, want %q", label, keys, "a界xz")
		}
		if len(clips) != len(wantClips) {
			t.Fatalf("%s: got %d clips %q, want %d", label, len(clips), clips, len(wantClips))
		}
		for i, want := range wantClips {
			if clips[i] == nil || !bytes.Equal(clips[i], want) {
				t.Fatalf("%s: clip %d = %q (%v), want %q", label, i, clips[i], clips[i] != nil, want)
			}
		}
	}
	for split := range len(stream) + 1 {
		var p Parser
		items := p.Feed([]byte(stream[:split]))
		items = append(items, p.Feed([]byte(stream[split:]))...)
		items = append(items, p.Flush()...)
		check("split "+strconv.Itoa(split), items)
	}
	var p Parser
	var items []Item
	for i := range len(stream) {
		items = append(items, p.Feed([]byte(stream[i:i+1]))...)
	}
	items = append(items, p.Flush()...)
	check("one byte at a time", items)
}

func TestParserClipboardFlushBoundaries(t *testing.T) {
	const openerStr = "\x1b]5522;"
	for n := 1; n < len(openerStr); n++ {
		var p Parser
		if got := p.Feed([]byte(openerStr[:n])); len(got) != 0 {
			t.Fatalf("partial opener %q produced %+v", openerStr[:n], got)
		}
		got := p.Flush()
		keys, clips := clipboardSummary(t, got)
		if string(keys) != openerStr[:n] || len(clips) != 0 {
			t.Fatalf("Flush of %q: keys %q, clips %q", openerStr[:n], keys, clips)
		}
	}

	var p Parser
	if got := p.Feed([]byte("\x1b]5522;abc")); len(got) != 0 {
		t.Fatalf("open clipboard packet produced %+v", got)
	}
	if got := p.Flush(); len(got) != 0 {
		t.Fatalf("Flush released open clipboard packet: %+v", got)
	}
	items := p.Feed([]byte("剪\x07"))
	keys, clips := clipboardSummary(t, items)
	if len(keys) != 0 || len(clips) != 1 || string(clips[0]) != "abc剪" {
		t.Fatalf("completed clipboard: keys %q, clips %q", keys, clips)
	}
}

func TestParserKeyBreaksOffUnterminatedClipboardPacket(t *testing.T) {
	const packet = "\x1b]5522;type=read;Zm9v"
	for _, key := range []string{"\x03", "\r", "\x7f", "\x1b[99;5u", "\x1bx"} {
		stream := packet + key + "q\x1b]5522;ok\x07"
		for split := len(oscClipboard); split <= len(stream); split++ {
			var p Parser
			items := p.Feed([]byte(stream[:split]))
			if split <= len(packet)+1 {
				if got := p.Flush(); len(got) != 0 {
					t.Fatalf("%q split %d: Flush released %+v", key, split, got)
				}
			}
			items = append(items, p.Feed([]byte(stream[split:]))...)
			keys, clips := clipboardSummary(t, items)
			if string(keys) != key+"q" || len(clips) != 1 || string(clips[0]) != "ok" {
				t.Fatalf("%q split %d: keys %q, clips %q", key, split, keys, clips)
			}
		}
	}
}

func TestParserClipboardInPasteAndOSC52(t *testing.T) {
	for _, input := range []string{
		"\x1b[200~\x1b]5522;raw\x07\x1b[201~",
		"\x1b]52;c;AAAA\x07",
		"\x1b]52;c;AAAA\x1b\\",
	} {
		for split := range len(input) + 1 {
			var p Parser
			items := p.Feed([]byte(input[:split]))
			items = append(items, p.Feed([]byte(input[split:]))...)
			items = append(items, p.Flush()...)
			keys, clips := clipboardSummary(t, items)
			if string(keys) != input || len(clips) != 0 {
				t.Fatalf("%q split %d: keys %q, clips %q", input, split, keys, clips)
			}
		}
	}

	// Once the paste opener is recognized, Flush pauses inside the paste must not extract packets.
	const pasteInput = "\x1b[200~\x1b]5522;raw\x07\x1b[201~"
	for split := range len(pasteInput) + 1 {
		if split < len(pasteOn) {
			continue
		}
		var p Parser
		items := p.Feed([]byte(pasteInput[:split]))
		items = append(items, p.Flush()...)
		items = append(items, p.Feed([]byte(pasteInput[split:]))...)
		keys, clips := clipboardSummary(t, items)
		if string(keys) != pasteInput || len(clips) != 0 {
			t.Fatalf("paste flush split %d: keys %q, clips %q", split, keys, clips)
		}
	}
}

func TestParserDropsOversizedClipboardPacket(t *testing.T) {
	// One 32 MiB+ buffer reused across all subtests.
	payload := bytes.Repeat([]byte("x"), MaxInputMessage+64)
	tail := []byte("\x07tail\x1b]5522;ok\x1b\\")
	wantKeys, wantClips := "tail", [][]byte{[]byte("ok")}

	check := func(label string, items []Item) {
		t.Helper()
		keys, clips := clipboardSummary(t, items)
		if string(keys) != wantKeys || len(clips) != 1 || !bytes.Equal(clips[0], wantClips[0]) {
			t.Fatalf("%s: got %d key bytes (want %q), %d clips (want %d)", label, len(keys), wantKeys, len(clips), len(wantClips))
		}
	}

	t.Run("streamed past limit", func(t *testing.T) {
		var p Parser
		items := p.Feed([]byte("\x1b]5522;"))
		items = append(items, p.Feed(payload)...)
		if len(items) != 0 {
			t.Fatalf("unterminated oversized stream emitted %d items", len(items))
		}
		items = append(items, p.Feed(tail)...)
		check("streamed past limit", items)
	})

	t.Run("broken off past limit", func(t *testing.T) {
		var p Parser
		items := p.Feed([]byte("\x1b]5522;"))
		items = append(items, p.Feed(payload)...)
		items = append(items, p.Feed([]byte("\x1b"))...)
		items = append(items, p.Flush()...)
		items = append(items, p.Feed([]byte("[99;5u"))...)
		if keys, clips := clipboardSummary(t, items); string(keys) != "\x1b[99;5u" || len(clips) != 0 {
			t.Fatalf("got %d key bytes, %d clips", len(keys), len(clips))
		}
	})

	t.Run("complete packet in one feed", func(t *testing.T) {
		frame := make([]byte, 0, len("\x1b]5522;")+len(payload)+len(tail))
		frame = append(frame, "\x1b]5522;"...)
		frame = append(frame, payload...)
		frame = append(frame, tail...)
		var p Parser
		items := p.Feed(frame)
		items = append(items, p.Flush()...)
		check("complete packet in one feed", items)
	})

	t.Run("exact size boundary", func(t *testing.T) {
		// end+term == MaxInputMessage fits; one byte more is dropped.
		fitBody := payload[:MaxInputMessage-len("\x1b]5522;")-1]
		var p Parser
		fit := append(append([]byte("\x1b]5522;"), fitBody...), '\x07')
		_, clips := clipboardSummary(t, p.Feed(fit))
		if len(clips) != 1 || len(clips[0]) != len(fitBody) {
			t.Fatalf("boundary packet not delivered: clips %d", len(clips))
		}
	})
}
