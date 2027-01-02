package so.stencil.platform;

import android.content.Context;
import android.os.Looper;
import android.text.InputType;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;

import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.ArrayList;

/**
 * Keyboards' input connection calls, replayed into the activity's real
 * connections on Android (tools/android/test-ime.sh). A simulated native field
 * answers the edits they send as native code does (ime.rs, the document's text
 * field): SELECT moves its selection, PREEDIT shows a composition over it,
 * COMMIT replaces it, DELETE presses Backspace and Delete, keys type. Its
 * reports come back to the activity after each call, as native code posts
 * them to the UI thread.
 */
public final class ImeReplayTest {
    private static final int COMMIT = 0;
    private static final int PREEDIT = 1;
    private static final int DELETE = 2;
    private static final int KEY_DOWN = 4;
    private static final int SELECT = 7;

    private static StencilActivity activity;
    private static View view;
    private static Field fieldMirror;
    private static long session = 100;
    private static Sim sim;
    // Native code's reports reach the activity one keyboard call late.
    private static boolean lag;

    private ImeReplayTest() {}

    /** The native side: a text field, or a terminal line (no field reported). */
    private static final class Sim {
        final boolean field;
        String text;
        int anchor;
        int focus;
        String preedit = "";
        final ArrayList<Object[]> reports = new ArrayList<>();
        final ArrayList<String> edits = new ArrayList<>();
        // How many reports were posted before the last keyboard call.
        int due;

        Sim(boolean field, String text) {
            this.field = field;
            this.text = text;
            anchor = focus = text.length();
        }

        int start() {
            return Math.min(anchor, focus);
        }

        int end() {
            return Math.max(anchor, focus);
        }

        void replace(String with) {
            int a = start();
            text = text.substring(0, a) + with + text.substring(end());
            anchor = focus = a + with.length();
        }

        void backspace() {
            if (anchor != focus) {
                replace("");
            } else if (focus > 0) {
                text = text.substring(0, focus - 1) + text.substring(focus);
                anchor = focus = focus - 1;
            }
        }

        void forwardDelete() {
            if (anchor != focus) {
                replace("");
            } else if (focus < text.length()) {
                text = text.substring(0, focus) + text.substring(focus + 1);
            }
        }

        void handle(long seq, int kind, String with, int start, int end) {
            edits.add(kind + ":'" + with + "'," + start + "," + end);
            switch (kind) {
                case SELECT:
                    anchor = Math.min(start, text.length());
                    focus = Math.min(end, text.length());
                    break;
                case PREEDIT:
                    preedit = with;
                    break;
                case COMMIT:
                    preedit = "";
                    if (!with.isEmpty()) {
                        replace(with);
                    } else if (anchor != focus) {
                        backspace();
                    }
                    break;
                case DELETE:
                    for (int n = 0; n < start; n++) {
                        backspace();
                    }
                    for (int n = 0; n < end; n++) {
                        forwardDelete();
                    }
                    break;
                case KEY_DOWN:
                    if (start == KeyEvent.KEYCODE_DEL) {
                        backspace();
                    } else if (!with.isEmpty()) {
                        replace(with);
                    }
                    break;
                default:
                    break;
            }
            if (field) {
                reports.add(new Object[] {seq, text, anchor, focus});
            }
        }

        /** What shows: the text with the composition at the selection. */
        String shown() {
            return text.substring(0, start()) + preedit + text.substring(end());
        }
    }

    /** Called by the shim (ime_replay.c) for each edit the activity sends native code. */
    public static void edit(long generation, long seq, int kind, String text, int start, int end) {
        if (generation == session) {
            sim.handle(seq, kind, text, start, end);
        }
    }

    /** Native code's reports reach the activity, as its UI thread runs them. */
    private static void settle() {
        int due = lag ? sim.due : sim.reports.size();
        ArrayList<Object[]> reports = new ArrayList<>(sim.reports.subList(0, due));
        sim.reports.subList(0, due).clear();
        sim.due = sim.reports.size();
        for (Object[] r : reports) {
            activity.setTextField(session, (Long) r[0], (String) r[1], (Integer) r[2],
                    (Integer) r[3], true, live);
        }
    }

    /** The keyboard's side of a connection; every call settles native code's reports. */
    private static final class Keyboard {
        private final String name;
        private EditorInfo info;
        private InputConnection ic;
        private Object mirror;
        int restarts;

        Keyboard(String name) {
            this.name = name;
            connect();
        }

        private void connect() {
            try {
                mirror = fieldMirror.get(activity);
            } catch (IllegalAccessException e) {
                throw new AssertionError(e);
            }
            info = new EditorInfo();
            ic = view.onCreateInputConnection(info);
            if (ic == null) {
                throw new AssertionError(name + ": no input connection");
            }
        }

        void expectType(int expected) {
            if (info.inputType != expected) {
                throw new AssertionError(name + ": input type " + info.inputType
                        + ", expected " + expected);
            }
        }

        /** Runs one call, then native code's reports; a restart reconnects. */
        void call(Runnable call) {
            call.run();
            settle();
            Object now;
            try {
                now = fieldMirror.get(activity);
            } catch (IllegalAccessException e) {
                throw new AssertionError(e);
            }
            if (now != mirror) {
                restarts++;
                connect();
            }
        }

        void batch(Runnable calls) {
            call(() -> {
                ic.beginBatchEdit();
                calls.run();
                ic.endBatchEdit();
            });
        }

        InputConnection ic() {
            return ic;
        }
    }

    private static boolean lagged;
    private static boolean live;
    // The program in the terminal reads prose.
    private static boolean prose;

    private static void start(boolean field, String text) {
        start(field, text, false);
    }

    private static void start(boolean field, String text, boolean liveEdits) {
        live = liveEdits;
        begin(field, text, false, false);
    }

    private static void start(boolean field, String text, boolean raw, boolean secret) {
        live = false;
        begin(field, text, raw, secret);
    }

    private static void begin(boolean field, String text, boolean raw, boolean secret) {
        session++;
        lag = lagged;
        sim = new Sim(field, text);
        if (field) {
            activity.setTextField(session, 0, text, text.length(), text.length(), true, live);
        } else {
            activity.setTextField(session, 0, null, 0, 0, prose, false);
        }
        activity.setTextInput(session, true, false, raw, secret);
    }

    private static void check(String name, Keyboard keyboard, String expected) {
        check(name, keyboard, expected, expected.length());
    }

    private static void check(String name, Keyboard keyboard, String expected, int cursor) {
        lag = false;
        settle();
        settle();
        name = (sim.field ? "field" : prose ? "prose terminal" : "terminal")
                + (lagged ? ", late reports" : "") + ": " + name;
        if (!sim.shown().equals(expected) || !sim.preedit.isEmpty()) {
            throw new AssertionError(name + ": native shows '" + sim.shown() + "' (composing '"
                    + sim.preedit + "'), not '" + expected + "'; edits " + sim.edits);
        }
        if (keyboard.restarts != 0) {
            throw new AssertionError(name + ": the input method restarted " + keyboard.restarts
                    + " times; edits " + sim.edits);
        }
        if (sim.field) {
            ExtractedText extracted = keyboard.ic().getExtractedText(new ExtractedTextRequest(), 0);
            String mirror = extracted.text.toString();
            if (!mirror.equals(expected) || extracted.selectionStart != cursor) {
                throw new AssertionError(name + ": the input method reads '" + mirror + "' at "
                        + extracted.selectionStart + ", not '" + expected + "'");
            }
        }
        if (sim.field && (sim.anchor != cursor || sim.focus != cursor)) {
            throw new AssertionError(name + ": native selects " + sim.anchor + ".." + sim.focus
                    + ", not " + cursor);
        }
        System.out.println("ok " + name);
    }

    /** Types {@code word} letter by letter as a composition. */
    private static void compose(Keyboard k, String word) {
        for (int n = 1; n <= word.length(); n++) {
            String part = word.substring(0, n);
            k.batch(() -> k.ic().setComposingText(part, 1));
            // SwiftKey reads all the text before the cursor, with styles, after each key.
            k.call(() -> k.ic().getExtractedText(new ExtractedTextRequest(), 0));
            k.call(() -> k.ic().getTextBeforeCursor(Integer.MAX_VALUE / 2, 1));
        }
    }

    /** SwiftKey's space: the word committed, then the space, in one batch. */
    private static void swiftKeySpace(Keyboard k, String word) {
        k.batch(() -> {
            k.ic().commitText(word, 1);
            k.ic().commitText(" ", 1);
        });
    }

    /**
     * SwiftKey types "hello world." in a field: each word composed and committed
     * with the space or period that ends it.
     */
    private static void swiftKeyHelloWorld(boolean field) {
        start(field, "");
        Keyboard k = new Keyboard("swiftkey");
        compose(k, "hello");
        swiftKeySpace(k, "hello");
        compose(k, "world");
        k.batch(() -> {
            k.ic().commitText("world", 1);
            k.ic().commitText(".", 1);
        });
        check("swiftkey commits words", k, "hello world.");
    }

    /**
     * Microsoft SwiftKey 9.13 typing "hello world." as recorded on Android 16: each
     * word finished, then its space or period committed; after the period it
     * re-marks "world." and finishes it, then adds a space. In a terminal it marks
     * offsets of its own (32..38, far before the text the connection made up),
     * which must not take back what was typed.
     */
    private static void swiftKeyRecorded(boolean field) {
        start(field, "");
        Keyboard k = new Keyboard("swiftkey recorded");
        compose(k, "hello");
        k.batch(() -> k.ic().finishComposingText());
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(" ", 1);
        });
        if (field) {
            k.batch(() -> {
                k.ic().setComposingRegion(6, 6);
                k.ic().finishComposingText();
            });
        }
        compose(k, "world");
        k.batch(() -> k.ic().finishComposingText());
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(".", 1);
        });
        int edits = sim.edits.size();
        k.batch(() -> {
            if (field) {
                k.ic().setComposingRegion(6, 12);
            } else {
                k.ic().setComposingRegion(32, 38);
            }
            k.ic().finishComposingText();
        });
        k.batch(() -> k.ic().commitText(" ", 1));
        noDeletion(edits);
        check("swiftkey's recorded hello world.", k, "hello world. ");
    }

    /**
     * After the period SwiftKey's region in a terminal names text the connection
     * doesn't know: what it composes there next goes in at the cursor, replacing
     * nothing typed before.
     */
    private static void swiftKeyForeignRegion() {
        start(false, "");
        Keyboard k = new Keyboard("foreign region");
        compose(k, "hello");
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(" ", 1);
        });
        compose(k, "world");
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(".", 1);
        });
        int edits = sim.edits.size();
        k.batch(() -> {
            k.ic().setComposingRegion(32, 38);
            k.ic().setComposingText("so", 1);
        });
        if (k.ic().replaceText(32, 38, "x", 1, null)) {
            throw new AssertionError("foreign region: replaced text the connection doesn't know");
        }
        k.batch(() -> k.ic().finishComposingText());
        noDeletion(edits);
        check("swiftkey's foreign region replaces nothing", k, "hello world.so");
    }

    /** A key pressed and released through the input connection. */
    private static void key(Keyboard k, int code, int meta) {
        for (int action : new int[] {KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP}) {
            k.call(() -> k.ic().sendKeyEvent(new KeyEvent(0, 0, action, code, 0, meta)));
        }
    }

    /**
     * Samsung Keyboard in Korean (calls rebuilt from issue #2407, not recorded): a
     * syllable, Space or a symbol as a key event, then the text from that syllable on
     * re-marked and composed over. Keys that type nothing leave no text to re-mark.
     */
    private static void samsungRemarksAfterKey() {
        int shift = KeyEvent.META_SHIFT_ON | KeyEvent.META_SHIFT_LEFT_ON;
        int ctrl = KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_LEFT_ON;
        Object[][] typing = {
            {"안", KeyEvent.KEYCODE_SPACE, 0, "안 녕"},
            {"한", KeyEvent.KEYCODE_MINUS, 0, "한-둘"},
            {"한", KeyEvent.KEYCODE_1, shift, "한!둘"},
        };
        for (Object[] t : typing) {
            String composed = (String) t[3];
            start(false, "");
            Keyboard k = new Keyboard("samsung");
            compose(k, (String) t[0]);
            k.batch(() -> k.ic().finishComposingText());
            key(k, (Integer) t[1], (Integer) t[2]);
            int end = k.ic().getSurroundingText(0, 0, 0).getOffset();
            k.batch(() -> {
                k.ic().setComposingRegion(end - 2, end);
                k.ic().setComposingText(composed, 1);
            });
            k.batch(() -> k.ic().finishComposingText());
            check("samsung composes over '" + composed.substring(0, 2) + "'", k, composed);
        }

        int[][] others = {{KeyEvent.KEYCODE_DPAD_LEFT, 0}, {KeyEvent.KEYCODE_TAB, 0},
            {KeyEvent.KEYCODE_A, ctrl}};
        for (int[] other : others) {
            start(false, "");
            Keyboard k = new Keyboard("samsung");
            k.call(() -> k.ic().commitText("한", 1));
            key(k, other[0], other[1]);
            int edits = sim.edits.size();
            int end = k.ic().getSurroundingText(0, 0, 0).getOffset();
            k.call(() -> k.ic().setComposingRegion(end - 1, end));
            noDeletion(edits);
        }
    }

    /** No edit since the first {@code from} deleted native text. */
    private static void noDeletion(int from) {
        for (String edit : sim.edits.subList(from, sim.edits.size())) {
            if (edit.startsWith(DELETE + ":")) {
                throw new AssertionError("deleted native text: " + sim.edits.subList(from,
                        sim.edits.size()));
            }
        }
    }

    /** The word finished (finishComposingText) before the space is committed. */
    private static void finishThenSpace(boolean field) {
        start(field, "");
        Keyboard k = new Keyboard("finish");
        compose(k, "hello");
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(" ", 1);
        });
        compose(k, "world");
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(".", 1);
        });
        check("finished words", k, "hello world.");
    }

    /** Autocorrection: "wprld" becomes "world" as the period commits it. */
    private static void autocorrect(boolean field) {
        start(field, "hello ");
        Keyboard k = new Keyboard("autocorrect");
        compose(k, "wprld");
        k.batch(() -> {
            k.ic().setComposingText("world", 1);
            k.ic().commitText("world", 1);
            k.ic().commitText(".", 1);
        });
        check("autocorrected word", k, "hello world.");
    }

    /**
     * Smart punctuation: the space committed after "world" is taken back before the
     * period goes in.
     */
    private static void punctuationSwap(boolean field) {
        start(field, "hello ");
        Keyboard k = new Keyboard("punctuation");
        compose(k, "world");
        swiftKeySpace(k, "world");
        k.batch(() -> {
            k.ic().deleteSurroundingText(1, 0);
            k.ic().commitText(". ", 1);
        });
        check("space swapped for a period", k,
                "hello world. ");
    }

    /** A committed word re-marked and replaced (a tapped suggestion). */
    private static void recompose(boolean field) {
        start(field, "hello ");
        Keyboard k = new Keyboard("recompose");
        compose(k, "wprld");
        swiftKeySpace(k, "wprld");
        int end = k.ic().getSurroundingText(0, 0, 0).getOffset() - 1;
        k.batch(() -> {
            k.ic().setComposingRegion(end - 5, end);
            k.ic().commitText("world", 1);
        });
        check("suggestion replaces the word", k, "hello world ", 11);
    }

    private static void slashCommandSelection() {
        start(true, "/", true);
        Keyboard k = new Keyboard("keyboard moves before command");
        compose(k, "review");
        k.call(() -> k.ic().setSelection(0, 0));
        k.call(() -> k.ic().commitText("x", 1));
        check("keyboard cursor move", k, "x/review", 1);

        start(true, "/", true);
        Keyboard app = new Keyboard("app moves before command");
        compose(app, "review");
        settle();
        sim.anchor = sim.focus = 0;
        activity.setTextField(session, Long.MAX_VALUE, sim.text, 0, 0, true, live);
        app.call(() -> app.ic().commitText("x", 1));
        check("app cursor move", app, "x/review", 1);

        start(true, "/", true);
        Keyboard next = new Keyboard("reconnected command");
        compose(next, "review");
        next.ic().closeConnection();
        next.connect();
        next.call(() -> next.ic().commitText("!", 1));
        check("reconnected command", next, "/review!");

        start(true, "/", true);
        Keyboard overlap = new Keyboard("overlapping connections");
        InputConnection previous = overlap.ic();
        overlap.connect();
        compose(overlap, "rev");
        previous.closeConnection();
        overlap.call(() -> overlap.ic().setComposingText("review", 1));
        overlap.call(() -> overlap.ic().finishComposingText());
        check("previous connection closes during composition", overlap, "/review");
    }

    private static void blurBeforeHandoff() {
        for (String initial : new String[] {"/", ""}) {
            start(true, initial, !initial.isEmpty());
            Keyboard k = new Keyboard("blur before handoff");
            compose(k, "rev");
            InputConnection owner = k.ic();
            k.connect();
            try {
                Method cancel = view.getClass().getDeclaredMethod("cancelConnection");
                cancel.setAccessible(true);
                cancel.invoke(view);
            } catch (ReflectiveOperationException e) {
                throw new AssertionError(e);
            }
            k.connect();
            if (owner.commitText("stale", 1)) {
                throw new AssertionError("previous connection survived blur");
            }
            k.call(() -> k.ic().commitText("!", 1));
            check("blur before handoff", k, initial.isEmpty() ? "!" : "/rev!");
        }
    }

    private static void liveCompletion() {
        start(true, "look at @");
        Keyboard k = new Keyboard("completion policy");
        compose(k, "s");
        settle();
        live = true;
        k.call(() -> activity.setTextField(session, Long.MAX_VALUE, sim.text,
                sim.anchor, sim.focus, true, live));
        if (!sim.text.equals("look at @s") || !sim.preedit.isEmpty()) {
            throw new AssertionError("pending composition not published: " + sim.edits);
        }
        k.call(() -> k.ic().setComposingText("src", 1));
        check("live mention without restart", k, "look at @src");
        live = false;
        k.batch(() -> {
            k.ic().finishComposingText();
            k.ic().commitText(" ", 1);
            k.ic().setComposingText("draft", 1);
        });
        if (!sim.preedit.equals("draft") || !sim.text.equals("look at @src ")) {
            throw new AssertionError("ordinary prose committed early: " + sim.edits);
        }
        k.call(() -> k.ic().finishComposingText());
        check("ordinary prose after mention", k, "look at @src draft");
    }

    private static void slashCommand() {
        start(true, "");
        Keyboard trigger = new Keyboard("composed trigger");
        trigger.call(() -> trigger.ic().setComposingText("/rev", 1));
        settle();
        live = true;
        trigger.call(() -> activity.setTextField(session, Long.MAX_VALUE, sim.text,
                sim.anchor, sim.focus, true, live));
        if (!sim.text.equals("/rev") || !sim.preedit.isEmpty()) {
            throw new AssertionError("composed trigger not published: " + sim.edits);
        }
        trigger.call(() -> trigger.ic().setComposingText("/review", 1));
        live = false;
        trigger.batch(() -> {
            trigger.ic().commitText("/review", 1);
            trigger.ic().commitText(" ", 1);
            trigger.ic().setComposingText("draft", 1);
        });
        if (!sim.text.equals("/review ") || !sim.preedit.equals("draft")) {
            throw new AssertionError("argument committed in the same batch: " + sim.edits);
        }
        trigger.call(() -> trigger.ic().finishComposingText());
        check("batched command argument", trigger, "/review draft");

        for (String separator : new String[] {" ", "\u00a0", "\n"}) {
            start(true, "/", true);
            Keyboard word = new Keyboard("uninterrupted command");
            compose(word, "review");
            String revision = "review" + separator + "draft";
            live = false;
            word.call(() -> word.ic().setComposingText(revision, 1));
            if (!sim.text.equals("/review") || !sim.preedit.equals(revision)) {
                throw new AssertionError("multiword revision committed early: " + sim.edits);
            }
            word.call(() -> word.ic().finishComposingText());
            check("uninterrupted command", word, "/" + revision);
        }

        for (String separator : new String[] {"-", " "}) {
            start(true, "/", true);
            Keyboard k = new Keyboard("slash command");
            compose(k, "review");
            if (!sim.text.equals("/review") || !sim.preedit.isEmpty()) {
                throw new AssertionError("command still awaiting commit: " + sim.edits);
            }
            k.batch(() -> {
                k.ic().commitText("review", 1);
                k.ic().commitText(separator, 1);
            });
            k.call(() -> k.ic().deleteSurroundingText(1, 0));
            check("slash command after '" + separator + "' and backspace", k, "/review");
        }
        start(true, "/review ");
        Keyboard k = new Keyboard("command arguments");
        compose(k, "draft");
        if (!sim.preedit.equals("draft") || !sim.text.equals("/review ")) {
            throw new AssertionError("argument committed early: " + sim.edits);
        }
        k.call(() -> k.ic().finishComposingText());
        check("command arguments", k, "/review draft");
    }

    /**
     * Gboard on Android 16 where the program reads prose: it commits each letter and,
     * at the space, tidies the word and the made-up spaces it read before it (45 units)
     * into " hello". The program's own text there stays; with nothing known left, a
     * deletion is one Backspace in that text.
     */
    private static void gboardTidiesSpaces() {
        start(false, "Say");
        Keyboard k = new Keyboard("gboard prose");
        for (char letter : "hello".toCharArray()) {
            k.call(() -> k.ic().commitText(String.valueOf(letter), 1));
        }
        String before = k.ic().getTextBeforeCursor(45, 0).toString();
        if (!before.equals(" hello")) {
            throw new AssertionError("gboard prose: reads '" + before + "'");
        }
        k.batch(() -> {
            k.ic().deleteSurroundingText(45, 0);
            k.ic().commitText(" hello", 1);
        });
        check("a deletion of a known word ends where it starts", k, "Say hello");
        k.call(() -> k.ic().deleteSurroundingText(6, 0));
        k.call(() -> k.ic().deleteSurroundingText(1, 0));
        check("a deletion of unknown text is a Backspace there", k, "Sa");
    }

    /**
     * AnySoftKeyboard typing "the to " fast where the program reads prose: the late
     * report of the space's cursor makes it finish the "t" already typed, and once it
     * hears of the word it takes that up again, at the cursor the extracted text names
     * (0 without one). The word replaces the letters typed, it doesn't follow them.
     */
    private static void anySoftKeyboardResumesWord() {
        start(false, "");
        Keyboard k = new Keyboard("anysoftkeyboard");
        compose(k, "the");
        k.call(() -> k.ic().commitText("the", 1));
        k.call(() -> k.ic().commitText(" ", 1));
        compose(k, "t");
        k.call(() -> k.ic().finishComposingText());
        k.batch(() -> {
            k.ic().finishComposingText();
            ExtractedText read = k.ic().getExtractedText(new ExtractedTextRequest(), 0);
            int cursor = read == null ? 0 : read.startOffset + read.selectionEnd;
            k.ic().setComposingRegion(cursor - 1, cursor);
        });
        k.call(() -> k.ic().setComposingText("to", 1));
        k.call(() -> k.ic().commitText("to", 1));
        k.call(() -> k.ic().commitText(" ", 1));
        check("a word taken up again replaces its first letters", k, "the to ");
        String read = k.ic().getExtractedText(new ExtractedTextRequest(), 0).text.toString();
        if (!read.equals(" the to  ")) {
            throw new AssertionError("anysoftkeyboard: reads '" + read + "'");
        }
    }

    /** Terminal and secret inputs where passwords open Xiaomi's Secure Keyboard, or not. */
    private static void inputModes(boolean secureKeyboard) {
        String system = secureKeyboard ? " (secure keyboard)" : "";
        start(false, "", true, false);
        Keyboard raw = new Keyboard("raw terminal" + system);
        raw.expectType(secureKeyboard ? InputType.TYPE_NULL
                : InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
                        | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                        | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        raw.call(() -> raw.ic().sendKeyEvent(
                new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_J)));
        check("raw key reaches the terminal on key down", raw, "j");
        raw.call(() -> raw.ic().sendKeyEvent(
                new KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_J)));
        check("key up does not repeat the key", raw, "j");
        raw.call(() -> raw.ic().commitText("k", 1));
        check("raw terminal also accepts direct commits", raw, "jk");

        start(false, "");
        Keyboard composing = new Keyboard("composing terminal" + system);
        composing.expectType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        composing.call(() -> composing.ic().setComposingText("ni", 1));
        if (!sim.text.isEmpty() || !sim.preedit.equals("ni")) {
            throw new AssertionError("terminal did not hold the preedit: " + sim.edits);
        }
        composing.call(() -> composing.ic().commitText("你", 1));
        check("only the selected candidate reaches the terminal", composing, "你");
        // The program's prompt starts, then stops, taking prose: no generation starts,
        // but the keyboard reads each input type in a new connection.
        for (boolean prose : new boolean[] {true, false}) {
            InputConnection old = composing.ic();
            composing.call(() -> activity.setTextField(session, 0, null, 0, 0, prose, false));
            if (old.commitText("stale", 1)) {
                throw new AssertionError("the connection of the other input type survived");
            }
            composing.connect();
            composing.expectType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                    | (prose ? InputType.TYPE_TEXT_FLAG_AUTO_CORRECT
                            : InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS));
        }

        for (boolean field : new boolean[] {false, true}) {
            start(field, "", true, true);
            Keyboard secret = new Keyboard((field ? "secret field" : "unmirrored secret") + system);
            secret.expectType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD
                    | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
            if ((secret.info.imeOptions & EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING) == 0) {
                throw new AssertionError("secret field allows personalized learning");
            }
        }
    }

    private static void webLayerTranslation() {
        WebLayer layer = new WebLayer(activity);
        View page = new View(activity);
        layer.addView(page);
        // A 100.5px box slides from x=.25 to x=.75. Its snapped width
        // changes by one pixel, but its page-zoomed viewport stays 67px.
        float[] look = {1, 1, 1, 1, 67, 40, 0, 0, 0, 0, 0, 0, 200, 200};
        layer.place(0, 0, 101, 60, look);
        if (page.getLayoutParams().width != 67 || page.getLayoutParams().height != 40) {
            throw new AssertionError("Page zoom did not set the layout viewport");
        }
        layer.place(1, 0, 100, 60, null);
        if (page.getLayoutParams().width != 67 || page.getScaleX() != 100f / 67
                || page.getScaleY() != 1.5f) {
            throw new AssertionError("Translation must scale the page without reflow");
        }
        layer.detach();
    }

    public static void main(String[] args) throws Exception {
        System.load(args[0]);
        Looper.prepareMainLooper();
        Class<?> threadClass = Class.forName("android.app.ActivityThread");
        Constructor<?> threadConstructor = threadClass.getDeclaredConstructor();
        threadConstructor.setAccessible(true);
        Object thread = threadConstructor.newInstance();
        Field current = threadClass.getDeclaredField("sCurrentActivityThread");
        current.setAccessible(true);
        current.set(null, thread);
        Context system = (Context) threadClass.getMethod("getSystemContext").invoke(thread);

        // The activity's Java state only, on the system context: no window, no
        // native library but the shim.
        Class<?> unsafeClass = Class.forName("sun.misc.Unsafe");
        Field singleton = unsafeClass.getDeclaredField("theUnsafe");
        singleton.setAccessible(true);
        Object unsafe = singleton.get(null);
        Method allocate = unsafeClass.getMethod("allocateInstance", Class.class);
        activity = (StencilActivity) allocate.invoke(unsafe, StencilActivity.class);
        Method attach = android.content.ContextWrapper.class.getDeclaredMethod(
                "attachBaseContext", Context.class);
        attach.setAccessible(true);
        attach.invoke(activity, system);
        Field theme = android.view.ContextThemeWrapper.class.getDeclaredField("mTheme");
        theme.setAccessible(true);
        theme.set(activity, system.getTheme());
        activity.surfaceStack = new android.widget.FrameLayout(activity);
        webLayerTranslation();

        // The editor view, focused in a focused window.
        Class<?> viewClass = Class.forName("so.stencil.platform.StencilActivity$EditorView");
        Constructor<?> viewConstructor = viewClass.getDeclaredConstructor(StencilActivity.class);
        viewConstructor.setAccessible(true);
        view = (View) viewConstructor.newInstance(activity);
        Field flags = View.class.getDeclaredField("mPrivateFlags");
        flags.setAccessible(true);
        flags.setInt(view, flags.getInt(view) | 0x2 /* PFLAG_FOCUSED */);
        Class<?> infoClass = Class.forName("android.view.View$AttachInfo");
        Object info = allocate.invoke(unsafe, infoClass);
        Field windowFocus = infoClass.getDeclaredField("mHasWindowFocus");
        windowFocus.setAccessible(true);
        windowFocus.setBoolean(info, true);
        Field attachInfo = View.class.getDeclaredField("mAttachInfo");
        attachInfo.setAccessible(true);
        attachInfo.set(view, info);
        Field editor = StencilActivity.class.getDeclaredField("editor");
        editor.setAccessible(true);
        editor.set(activity, view);
        fieldMirror = StencilActivity.class.getDeclaredField("field");
        fieldMirror.setAccessible(true);

        Field secureKeyboard = StencilActivity.class.getDeclaredField("secureKeyboard");
        secureKeyboard.setAccessible(true);

        int failed = 0;
        for (boolean on : new boolean[] {true, false}) {
            secureKeyboard.setBoolean(activity, on);
            try {
                inputModes(on);
            } catch (AssertionError e) {
                failed++;
                System.out.println("FAIL " + e.getMessage());
            }
        }
        for (int mode = 0; mode < 5; mode++) {
            boolean field = mode % 2 == 0 && mode < 4;
            lagged = mode == 2 || mode == 3;
            prose = mode == 4;
            Runnable[] cases = {
                () -> {
                    if (field) {
                        slashCommand();
                        liveCompletion();
                        slashCommandSelection();
                        blurBeforeHandoff();
                    }
                },
                () -> swiftKeyHelloWorld(field),
                () -> finishThenSpace(field),
                () -> autocorrect(field),
                () -> punctuationSwap(field),
                () -> recompose(field),
                () -> swiftKeyRecorded(field),
                () -> {
                    if (!field) {
                        swiftKeyForeignRegion();
                        samsungRemarksAfterKey();
                    }
                },
                () -> {
                    if (prose) {
                        gboardTidiesSpaces();
                        anySoftKeyboardResumesWord();
                    }
                },
            };
            for (Runnable c : cases) {
                try {
                    c.run();
                } catch (AssertionError e) {
                    failed++;
                    System.out.println("FAIL " + e.getMessage());
                }
            }
        }
        if (failed != 0) {
            System.out.println(failed + " failed");
            System.exit(1);
        }
        System.out.println("Android IME replay passed");
    }
}
