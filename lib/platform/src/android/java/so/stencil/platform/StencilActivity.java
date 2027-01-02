package so.stencil.platform;

import android.app.NativeActivity;
import android.app.PendingIntent;
import android.content.ActivityNotFoundException;
import android.content.BroadcastReceiver;
import android.content.ClipData;
import android.content.ComponentName;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.content.pm.ProviderInfo;
import android.content.pm.ResolveInfo;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Insets;
import android.graphics.Matrix;
import android.graphics.Rect;
import android.media.ExifInterface;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.provider.Settings;
import android.text.Editable;
import android.text.InputType;
import android.text.Selection;
import android.util.Log;
import android.view.ActionMode;
import android.view.KeyEvent;
import android.view.Menu;
import android.view.MenuItem;
import android.view.MotionEvent;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewTreeObserver;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsAnimation;
import android.view.WindowManager;
import android.view.animation.AnimationUtils;
import android.view.animation.Interpolator;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.CorrectionInfo;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodInfo;
import android.view.inputmethod.InputMethodManager;
import android.view.inputmethod.SurroundingText;
import android.view.inputmethod.TextAttribute;
import android.view.inputmethod.TextSnapshot;
import android.webkit.WebView;
import android.widget.FrameLayout;
import android.widget.Magnifier;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.text.BreakIterator;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;

/**
 * NativeActivity's surface and input queue, with web pages over the surface, an
 * editor only for IME input, the edit menu and loupe, and a pre-draw gate keeping
 * the launch screen until the first native frame presented. Native code posts notifications through
 * it (StencilNotifications) and hears their taps and buttons from it; it asks for
 * the push service's token and keeps the keys of pushed notifications through it
 * too (PushStore), and shows each host's live update through it (LiveUpdate),
 * whose answer buttons open it. It opens the system's photo picker, camera app and
 * document picker for native code as well, and hands back what the user chose. The
 * images other apps share with Tern it copies into its cache for native code.
 */
public final class StencilActivity extends NativeActivity {
    private static final int COMMIT = 0;
    private static final int PREEDIT = 1;
    private static final int DELETE = 2;
    private static final int COMMAND = 3;
    private static final int KEY_DOWN = 4;
    private static final int KEY_UP = 5;
    private static final int KEY_REPEAT = 6;
    // The range of the native field the next COMMIT or PREEDIT replaces (UTF-16).
    private static final int SELECT = 7;
    // The generation of edit menu picks: they belong to no input connection.
    private static final long MENU_SESSION = -1;
    private static final String TAG = "stencil";
    // Committed text an input connection keeps to measure deletions in (UTF-16 units).
    private static final int COMMITTED_TAIL = 256;
    // Most characters taken back from committed text at once (ime.rs MAX_DELETE).
    private static final int MAX_UNCOMMIT = 64;
    // The input method's offset of the cursor when a connection starts. The native
    // document isn't mirrored: text the connection doesn't know reads as PAD, so the
    // input method sees text on both sides of the cursor to move over.
    private static final int ORIGIN = 1 << 16;
    private static final char PAD = ' ';
    // Most arrow presses one cursor move replays; a longer jump is one Home or End.
    private static final int MAX_CURSOR_KEYS = 64;

    // NativeActivity can initialize Rust inside super.onCreate, before editor exists.
    private long generation;
    private boolean inputEnabled;
    private boolean keyboardRequested;
    // The keyboard types each key at once where native code reports no field (a
    // terminal whose input takes no input method): see editorInputType.
    private boolean rawKeys;
    // Where native code reports no field, the input takes prose all the same (a coding
    // agent's prompt in a terminal): the keyboard may suggest and correct words.
    private boolean prose;
    // The system swaps the keyboard for Xiaomi's Secure Keyboard in password inputs
    // (see secureKeyboardOn); read whenever the window gains focus, as the user turns
    // it off in the system's settings.
    private boolean secureKeyboard;
    // The focused input takes a secret: the keyboard types a password (see
    // SECRET_INPUT_TYPE).
    private boolean secretKeys;
    // The insets last pushed to native code (UI thread only).
    private boolean insetsPushed;
    private boolean keyboardVisible;
    private int backGestureLeft;
    private int backGestureRight;
    // The first native frame presented: the launch screen may go (UI thread only).
    private boolean presented;
    private EditorView editor;
    private View nativeContent;
    private SurfaceView nativeSurface;
    FrameLayout surfaceStack;
    private final WebViews webViews = new WebViews(this);
    // Native code registered nativeOpenUrl and nativeReceived (UI thread only);
    // until then, the launch link and the shares copied, oldest first, wait here.
    private boolean nativeReady;
    private String pendingUrl;
    private final ArrayList<Runnable> pendingReceived = new ArrayList<>();
    // The last intent whose link or shared images were forwarded: each delivery
    // is handled once.
    private Intent forwarded;
    // Native code registered nativeNotificationClicked (UI thread only); until then,
    // the tapped notification that launched the activity waits here.
    private static boolean clicksReady;
    private String pendingClick;
    // The answer whose button launched the activity, likewise: the grant, the
    // approval and the answer.
    private String[] pendingAnswer;
    // The activity is resumed: the user is in the app. Set on the UI thread, read
    // on the messaging service's.
    private static volatile boolean resumed;
    // The messaging service's class: in the APK only when it was built with push.
    private static final String PUSH_SERVICE = "so.stencil.platform.StencilMessagingService";
    // Native code asked for the push token, so nativePushToken is registered and
    // the app wants every later token too. Set on native code's thread, read on the
    // UI thread and the messaging service's.
    private static volatile boolean pushWanted;
    // The number of the last edit sent to native code, of any generation, and of
    // the last one sent in this generation (0: none). Native code reports the
    // last one it handled (its ack): a field report older than lastSeq misses
    // edits this side already applied (UI thread only).
    private long nextSeq;
    private long lastSeq;
    // The focused field native code reports, as the input method edits it; null
    // when the focused input has none (terminals), or for another generation.
    private FieldMirror field;
    // The floating edit menu while it shows, where it points (in nativeContent's
    // coordinates) and its items.
    private ActionMode editMenu;
    private final Rect editMenuRect = new Rect();
    private boolean menuCut;
    private boolean menuCopy;
    private boolean menuPaste;
    private boolean menuSelectAll;
    private Magnifier loupe;

    private static native void nativeEdit(
            long generation, long seq, int kind, String text, int start, int end);

    private static native void nativeInsets(
            boolean keyboardVisible, int backGestureLeft, int backGestureRight);

    static native void nativeWebEvent(long id, int kind, String value, double a, double b);

    static native void nativeWebSnapshot(long id, int width, int height, int stride, ByteBuffer rgba);
    /**
     * What the window's foot keeps clear of while the keyboard slides, in pixels; -1 once
     * it has landed.
     */
    private static native void nativeKeyboardSlide(int foot);

    private static native void nativeOpenUrl(String url);

    private static native void nativeReceived(String[] paths, String text);

    /** The system runs short of memory: the native loop lets go of what it can make again. */
    private static native void nativeMemoryShort();

    private static native void nativeNotificationClicked(String id, String action);

    private static native void nativeLiveUpdateAnswer(String grant, String ask, String answer);

    /** Resolves a live update label on the native thread showing the update. */
    private static native String nativeLiveText(String key, long count);

    private static String liveLabel(String key, long count) {
        return nativeLiveText("live_activity.android." + key, count);
    }

    private static native void nativePushToken(String token, String error);

    private static native void nativePicked(
            long id, String[] names, String[] mimes, byte[][] data);

    private static native String nativePictureType(byte[] bytes);

    private static native void nativeShared(String target);
    private static native String nativeShareType(String first, String next);

    // The request codes of the pickers' results (picker.rs).
    private static final int PICK_PHOTOS = 0x5701;
    private static final int TAKE_PHOTO = 0x5702;
    private static final int PICK_DOCUMENTS = 0x5703;
    // The share sheet's request code, and the broadcast its chooser sends with the
    // target picked (share.rs).
    private static final int SHARE = 0x5704;
    private static final String SHARE_CHOSEN = "so.stencil.platform.SHARE_CHOSEN";
    // The share sheet shows, and the package of the target picked in it so far (UI
    // thread only); the receiver of SHARE_CHOSEN, once one was shown.
    private boolean shareOpen;
    private String shareTarget;
    private BroadcastReceiver shareReceiver;
    // requestPermissions' code for the camera permission ahead of a capture (camera.rs
    // asks with 1, storage.rs with 2, StencilNotifications with 3).
    private static final int CAPTURE_PERMISSION = 4;
    private static final String CAMERA_PERMISSION = "android.permission.CAMERA";
    // Android 13's photo picker, and how many pictures it may return at most.
    private static final String ACTION_PICK_IMAGES = "android.provider.action.PICK_IMAGES";
    private static final String EXTRA_PICK_IMAGES_MAX = "android.provider.extra.PICK_IMAGES_MAX";
    private static final int PICK_IMAGES_MAX = 20;
    // The native request the picker shown answers (UI thread only); 0: none.
    private long pickRequest;
    // What that request waits for: the request code of its picker's result, or
    // CAPTURE_PERMISSION while the user is asked for the camera.
    private int pickAwaits;
    // The localized name for a result with no name from its provider.
    private String pickName;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        WebProfiles.onStartup(this);
        View decor = getWindow().getDecorView();
        decor.getViewTreeObserver().addOnPreDrawListener(new ViewTreeObserver.OnPreDrawListener() {
            @Override
            public boolean onPreDraw() {
                // Layout and native-surface creation still run; only the framework's
                // draw-complete report (and with it the launch screen's dismissal) waits.
                if (!presented) {
                    return false;
                }
                decor.getViewTreeObserver().removeOnPreDrawListener(this);
                return true;
            }
        });
        ViewGroup content = findViewById(android.R.id.content);
        nativeContent = content.getChildAt(0);
        // With takeSurface(this), Android skips drawing the entire view tree. Give
        // NativeActivity the same full-window surface via a SurfaceView instead.
        // Its original content still reports the inset rect and owns no pixels;
        // the native queue still gets first refusal on every gesture.
        getWindow().takeSurface(null);
        // Let the surface's background show beneath the system bar icons.
        getWindow().setStatusBarColor(android.graphics.Color.TRANSPARENT);
        getWindow().setNavigationBarColor(android.graphics.Color.TRANSPARENT);
        nativeSurface = new SurfaceView(this);
        nativeSurface.getHolder().addCallback(this);
        surfaceStack = new FrameLayout(this);
        surfaceStack.setMotionEventSplittingEnabled(false);
        surfaceStack.addView(nativeSurface);
        ((ViewGroup) decor).addView(surfaceStack,
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);

        editor = new EditorView();
        addContentView(editor, new ViewGroup.LayoutParams(1, 1));
        // Native focus changes may arrive before the page lets go of the IME.
        decor.getViewTreeObserver().addOnGlobalFocusChangeListener((before, after) -> {
            if (before == editor && after instanceof WebView) {
                // Dismiss the address keyboard before WebView handles the tap.
                // A tap on a page field can then request its own keyboard.
                inputMethodManager().hideSoftInputFromWindow(editor.getWindowToken(), 0);
            } else if (before instanceof WebView && !surfaceStack.hasFocus()) {
                editor.post(() -> applyTextInput(false));
            }
        });
        editor.getViewTreeObserver().addOnGlobalLayoutListener(() -> {
            WindowInsets insets = editor.getRootWindowInsets();
            boolean keyboard = insets != null && (Build.VERSION.SDK_INT >= 30
                    ? insets.isVisible(WindowInsets.Type.ime())
                    : insets.getSystemWindowInsetBottom() > insets.getStableInsetBottom());
            int left = 0;
            int right = 0;
            if (insets != null && Build.VERSION.SDK_INT >= 29) {
                Insets gestures = insets.getSystemGestureInsets();
                left = gestures.left;
                right = gestures.right;
            }
            // Native input reads its own copy on every touch down and Back press:
            // push only changes rather than have it call into Java per event.
            if (insetsPushed && keyboard == keyboardVisible
                    && left == backGestureLeft && right == backGestureRight) {
                return;
            }
            insetsPushed = true;
            keyboardVisible = keyboard;
            backGestureLeft = left;
            backGestureRight = right;
            nativeInsets(keyboard, left, right);
        });
        // Android 12 never shows the keyboard of a window that follows it but draws
        // without the system's renderer, as this one does: it queues the keyboard's
        // moves for a frame that does not come.
        if (Build.VERSION.SDK_INT >= 33) {
            decor.setWindowInsetsAnimationCallback(new KeyboardSlide(decor));
        }
        applyTextInput(true);
        // A recreated activity or a launch from Recents carries the link it
        // already opened.
        if (savedInstanceState == null) {
            forwardUrl(getIntent());
            forwardReceived(getIntent());
            forwardClick(getIntent());
        }
    }

    /**
     * Follows the software keyboard as it slides (Android 13 and later). The system lays
     * the window out for the keyboard's resting place before it moves; native code keeps
     * the window's foot on the moving keyboard instead, until it lands.
     */
    private static final class KeyboardSlide extends WindowInsetsAnimation.Callback {
        // How far the window goes ahead of the keyboard on its way down, in ms. The window's
        // frames show a little later than the keyboard's own: on its way up the keyboard
        // hides that, on its way down a gap would open between them.
        private static final int LEAD = 30;
        // Display frames to wait for the inset a slide up left out.
        private static final int PATIENCE = 30;

        private final View decor;
        // The slide under way, once prepared.
        private WindowInsetsAnimation slide;
        // The keyboard's inset at rest, hidden and shown; the slide goes up.
        private int low;
        private int high;
        private boolean rising;
        // The keyboard's inset a frame ago, and that frame's time in ms.
        private int before;
        private long time;
        // The keyboard's inset when it last rested, the window's height then, and which
        // keyboard it was.
        private boolean resting = true;
        private int rest;
        private int room;
        private String board;
        // What the slide up under way leaves out of that inset. Gboard on Android 17,
        // reopened, slides in with a fraction of its inset (145 of 1044 px on a Pixel 10
        // Pro) and has all of it only once it has landed. A floating keyboard has none,
        // and nothing is missing.
        private int missing;
        private int patience;

        KeyboardSlide(View decor) {
            super(DISPATCH_MODE_CONTINUE_ON_SUBTREE);
            this.decor = decor;
        }

        @Override
        public void onPrepare(WindowInsetsAnimation animation) {
            WindowInsets insets = decor.getRootWindowInsets();
            if ((animation.getTypeMask() & WindowInsets.Type.ime()) == 0 || insets == null) {
                return;
            }
            slide = animation;
            int keyboard = insets.getInsets(WindowInsets.Type.ime()).bottom;
            if (resting && keyboard > 0) {
                rest = keyboard;
                room = decor.getHeight();
                board = board();
            }
            resting = false;
            missing = 0;
            follow(insets, keyboard);
        }

        @Override
        public WindowInsetsAnimation.Bounds onStart(
                WindowInsetsAnimation animation, WindowInsetsAnimation.Bounds bounds) {
            WindowInsets insets = decor.getRootWindowInsets();
            if (animation == slide && insets != null) {
                low = bounds.getLowerBound().bottom;
                high = bounds.getUpperBound().bottom;
                rising = insets.isVisible(WindowInsets.Type.ime());
                if (Build.VERSION.SDK_INT >= 37 && rising && high > 0 && high < rest / 4
                        && room == decor.getHeight() && board().equals(board)) {
                    missing = rest - high;
                }
                time = 0;
            }
            return bounds;
        }

        @Override
        public WindowInsets onProgress(
                WindowInsets insets, List<WindowInsetsAnimation> running) {
            if (slide == null || !running.contains(slide)) {
                return insets;
            }
            int keyboard = insets.getInsets(WindowInsets.Type.ime()).bottom;
            // A keyboard that leaves moves the window no further once it is behind the bars:
            // it has landed there, well before the slide ends. A back swipe, whose slide has
            // no duration, may still bring it back.
            if (!rising && slide.getDurationMillis() > 0 && keyboard <= bars(insets)) {
                nativeKeyboardSlide(-1);
            } else {
                follow(insets, rising ? keyboard : ahead(keyboard));
            }
            return insets;
        }

        // Where the keyboard on its way down will be in LEAD ms.
        private int ahead(int keyboard) {
            Interpolator curve = slide.getInterpolator();
            long ms = slide.getDurationMillis();
            if (curve != null && ms > 0) {
                float gone = curve.getInterpolation(
                        Math.min(slide.getFraction() + LEAD / (float) ms, 1));
                return Math.round(high + (low - high) * gone);
            }
            // A back swipe's slide tells neither: the keyboard goes on as fast as it went
            // since the last frame.
            long now = AnimationUtils.currentAnimationTimeMillis();
            float speed = (keyboard - before) / (float) Math.max(now - time, 1);
            before = keyboard;
            time = now;
            return Math.max(low, keyboard + Math.round(Math.min(speed, 0) * LEAD));
        }

        @Override
        public void onEnd(WindowInsetsAnimation animation) {
            if (animation != slide) {
                return;
            }
            slide = null;
            patience = missing > 0 ? PATIENCE : 0;
            decor.post(this::land);
        }

        private void land() {
            // A slide that turns around ends the one before just before it prepares.
            if (slide != null || resting) {
                return;
            }
            WindowInsets insets = decor.getRootWindowInsets();
            if (patience-- > 0 && insets != null
                    && insets.getInsets(WindowInsets.Type.ime()).bottom == high) {
                decor.postOnAnimation(this::land);
                return;
            }
            resting = true;
            nativeKeyboardSlide(-1);
        }

        // Puts the window's foot on the keyboard, or on the bars while that is behind them.
        private void follow(WindowInsets insets, int keyboard) {
            nativeKeyboardSlide(Math.max(keyboard + missing, bars(insets)));
        }

        private static int bars(WindowInsets insets) {
            return insets.getInsets(WindowInsets.Type.systemBars()).bottom;
        }

        // Which keyboard the user has, and whether a hardware one stands in for its keys.
        private String board() {
            if (Build.VERSION.SDK_INT < 37) {
                return "";
            }
            InputMethodInfo info = decor.getContext()
                    .getSystemService(InputMethodManager.class).getCurrentInputMethodInfo();
            int hard = decor.getResources().getConfiguration().hardKeyboardHidden;
            return (info == null ? "" : info.getId()) + hard;
        }
    }

    // NativeActivity hands only onLowMemory to the native side; the levels
    // of onTrimMemory that mean the system is reclaiming memory (running
    // low, or the app kept in the background) go too. UI_HIDDEN alone only
    // says the app left the screen.
    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        if (nativeReady && level >= TRIM_MEMORY_RUNNING_LOW && level != TRIM_MEMORY_UI_HIDDEN) {
            nativeMemoryShort();
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        forwardUrl(intent);
        forwardReceived(intent);
        forwardClick(intent);
    }

    /**
     * Makes {@code id} the native request a picker answers (UI thread), waiting for
     * {@code awaits}; a request still open is answered with nothing first.
     */
    private void beginPick(long id, int awaits, String name) {
        if (pickRequest != 0) {
            pickedNothing(pickRequest);
        }
        pickRequest = id;
        pickAwaits = awaits;
        pickName = name;
    }

    /** Answers the open request with nothing (UI thread): no picker shows for it. */
    private void endPick() {
        long id = pickRequest;
        pickRequest = 0;
        pickedNothing(id);
    }

    /** Answers native request {@code id} with nothing. */
    private static void pickedNothing(long id) {
        nativePicked(id, new String[0], new String[0], new byte[0][]);
    }

    /**
     * Starts the open request's picker (UI thread), whose result comes back under
     * {@code request}; without an app that shows it, the request is answered with
     * nothing.
     */
    private void startPicker(Intent intent, int request) {
        try {
            startActivityForResult(intent, request);
        } catch (ActivityNotFoundException | SecurityException e) {
            Log.w(TAG, "no picker to show", e);
            endPick();
        }
    }

    /**
     * Called by native code on the UI thread: shows the system's photo picker for
     * native request {@code id} (Android 13's, else the image chooser; neither needs
     * a storage permission). The pictures chosen come back through nativePicked
     * once read, one of a type programs don't read (HEIC) as JPEG; a request still
     * open is answered with none first.
     */
    public void pickPhotos(long id, boolean multiple, String name) {
        beginPick(id, PICK_PHOTOS, name);
        Intent intent;
        if (Build.VERSION.SDK_INT >= 33) {
            intent = new Intent(ACTION_PICK_IMAGES);
            intent.setType(FileMediaCatalog.IMAGE);
            if (multiple) {
                intent.putExtra(EXTRA_PICK_IMAGES_MAX, PICK_IMAGES_MAX);
            }
        } else {
            intent = new Intent(Intent.ACTION_GET_CONTENT);
            intent.setType(FileMediaCatalog.IMAGE);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple);
        }
        startPicker(intent, PICK_PHOTOS);
    }

    /**
     * Called by native code on the UI thread: has the system's camera app take one
     * picture for native request {@code id}, which comes back through nativePicked as
     * a JPEG with its pixels upright (nothing when the user took none); a request
     * still open is answered with nothing first. The app declares the camera
     * permission (the pairing scanner's), and the system refuses the capture to an
     * app that declares it without holding it: the user is asked for it first.
     */
    public void takePhoto(long id, String name) {
        beginPick(id, CAPTURE_PERMISSION, name);
        if (!getPackageManager().hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) {
            endPick();
        } else if (checkSelfPermission(CAMERA_PERMISSION) == PackageManager.PERMISSION_GRANTED) {
            capture();
        } else {
            requestPermissions(new String[] {CAMERA_PERMISSION}, CAPTURE_PERMISSION);
        }
    }

    /**
     * Opens the camera app for the open request (UI thread). It writes the picture to
     * StencilCaptureProvider's file in the app's cache, not to the user's gallery.
     */
    private void capture() {
        pickAwaits = TAKE_PHOTO;
        // A camera app that leaves the file alone must not answer with an earlier
        // picture, nor one that writes less than the file held leave its tail.
        StencilCaptureProvider.file(this).delete();
        Uri output = StencilCaptureProvider.uri(this);
        Intent intent = new Intent(MediaStore.ACTION_IMAGE_CAPTURE);
        intent.putExtra(MediaStore.EXTRA_OUTPUT, output);
        // An extra grants nothing: the camera app's access to the file travels with
        // the intent's clip.
        intent.setClipData(ClipData.newRawUri("", output));
        intent.addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                | Intent.FLAG_GRANT_READ_URI_PERMISSION);
        startPicker(intent, TAKE_PHOTO);
    }

    /**
     * Called by native code on the UI thread: shows the system's document picker for
     * native request {@code id}, listing the documents of {@code extensions}' types
     * when there are some and each has a MIME type (any document otherwise). The
     * documents chosen come back through nativePicked as they are once read; a
     * request still open is answered with none first.
     */
    public void pickDocuments(long id, boolean multiple, String[] extensions, String name) {
        beginPick(id, PICK_DOCUMENTS, name);
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple);
        String[] types = FileMedia.filter(extensions);
        if (types != null) {
            intent.putExtra(Intent.EXTRA_MIME_TYPES, types);
        }
        startPicker(intent, PICK_DOCUMENTS);
    }

    /**
     * Called by native code on the UI thread: opens {@code url} in the app the system
     * picks for it, logging when none does.
     */
    public void openUrl(String url) {
        try {
            startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url)));
        } catch (ActivityNotFoundException | SecurityException e) {
            Log.w(TAG, "no app opens the link", e);
        } catch (RuntimeException e) {
            // A file: URI leaving the app (FileUriExposedException).
            Log.w(TAG, "cannot open the link", e);
        }
    }

    /**
     * Called by native code on the UI thread: opens the file at the absolute
     * {@code path} in the app the system picks for its type (ACTION_VIEW over
     * StencilShareProvider's URI, lent read-only to that app alone), logging when
     * none does.
     */
    public void openPath(String path) {
        Uri uri = StencilShareProvider.uri(this, path);
        Intent view = new Intent(Intent.ACTION_VIEW)
                .setDataAndType(uri, FileMedia.forPath(path))
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        try {
            startActivity(view);
        } catch (ActivityNotFoundException | SecurityException e) {
            Log.w(TAG, "no app opens the file", e);
        }
    }

    /**
     * Called by native code on the UI thread: shows the system's share sheet for
     * {@code text} and the {@code files} at those absolute paths (StencilShareProvider
     * lends them to the target picked), headed {@code title} (also the subject).
     * nativeShared answers with the target's package once the sheet closes (null:
     * canceled); a share still open is answered first.
     */
    public void share(String title, String text, String[] files) {
        finishShare();
        ArrayList<Uri> streams = new ArrayList<>();
        String type = null;
        for (String path : files) {
            streams.add(StencilShareProvider.uri(this, path));
            String offered = FileMedia.forPath(path);
            type = type == null ? offered : nativeShareType(type, offered);
        }
        Intent send;
        if (streams.size() > 1) {
            send = new Intent(Intent.ACTION_SEND_MULTIPLE);
            send.putParcelableArrayListExtra(Intent.EXTRA_STREAM, streams);
        } else {
            send = new Intent(Intent.ACTION_SEND);
        }
        if (streams.isEmpty()) {
            send.setType(FileMediaCatalog.TEXT);
        } else {
            send.setType(type);
            if (streams.size() == 1) {
                send.putExtra(Intent.EXTRA_STREAM, streams.get(0));
            }
            // An extra grants nothing: the target's access to the files travels with
            // the intent's clip.
            ClipData clip = ClipData.newRawUri("", streams.get(0));
            for (int i = 1; i < streams.size(); i++) {
                clip.addItem(new ClipData.Item(streams.get(i)));
            }
            send.setClipData(clip);
            send.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        }
        if (text != null) {
            send.putExtra(Intent.EXTRA_TEXT, text);
        }
        if (title != null) {
            send.putExtra(Intent.EXTRA_SUBJECT, title);
        }
        listenForShareTarget();
        // Mutable: the chooser fills in the component picked.
        int flags = PendingIntent.FLAG_UPDATE_CURRENT
                | (Build.VERSION.SDK_INT >= 31 ? PendingIntent.FLAG_MUTABLE : 0);
        PendingIntent chosen = PendingIntent.getBroadcast(
                this, SHARE, new Intent(SHARE_CHOSEN).setPackage(getPackageName()), flags);
        shareOpen = true;
        try {
            startActivityForResult(
                    Intent.createChooser(send, title, chosen.getIntentSender()), SHARE);
        } catch (ActivityNotFoundException | SecurityException e) {
            Log.w(TAG, "cannot show the share sheet", e);
            finishShare();
        }
    }

    /** Registers the receiver of the target the share sheet's chooser reports, once. */
    private void listenForShareTarget() {
        if (shareReceiver != null) {
            return;
        }
        shareReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                ComponentName target = intent.getParcelableExtra(Intent.EXTRA_CHOSEN_COMPONENT);
                if (shareOpen && target != null) {
                    shareTarget = target.getPackageName();
                }
            }
        };
        IntentFilter filter = new IntentFilter(SHARE_CHOSEN);
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(shareReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(shareReceiver, filter);
        }
    }

    /** Answers the share sheet still open with the target picked in it, if any. */
    private void finishShare() {
        if (!shareOpen) {
            return;
        }
        shareOpen = false;
        String target = shareTarget;
        shareTarget = null;
        nativeShared(target);
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == SHARE) {
            finishShare();
            return;
        }
        if (pickRequest == 0 || request != pickAwaits) {
            return;
        }
        final long id = pickRequest;
        final String name = pickName;
        pickRequest = 0;
        if (request == TAKE_PHOTO) {
            revokeUriPermission(StencilCaptureProvider.uri(this),
                    Intent.FLAG_GRANT_WRITE_URI_PERMISSION | Intent.FLAG_GRANT_READ_URI_PERMISSION);
            final File file = StencilCaptureProvider.file(this);
            final boolean taken = result == RESULT_OK;
            new Thread(() -> readCapture(id, file, taken, name), "stencil-picker").start();
            return;
        }
        final ArrayList<Uri> uris = new ArrayList<>();
        if (result == RESULT_OK && data != null) {
            ClipData clip = data.getClipData();
            if (clip != null) {
                for (int i = 0; i < clip.getItemCount(); i++) {
                    Uri uri = clip.getItemAt(i).getUri();
                    if (uri != null) {
                        uris.add(uri);
                    }
                }
            } else if (data.getData() != null) {
                uris.add(data.getData());
            }
        }
        final ContentResolver resolver = getContentResolver();
        final boolean photos = request == PICK_PHOTOS;
        new Thread(() -> readPicked(resolver, id, uris, photos, name), "stencil-picker").start();
    }

    /**
     * Reads what was picked at {@code uris} and hands it to native code as request
     * {@code id}'s answer (off the UI thread); an item that can't be read is left out.
     * {@code photos} of a type programs don't read (HEIC) are re-encoded as JPEG;
     * documents pass as they are.
     */
    private static void readPicked(
            ContentResolver resolver, long id, ArrayList<Uri> uris, boolean photos,
            String fallbackName) {
        ArrayList<String> names = new ArrayList<>();
        ArrayList<String> mimes = new ArrayList<>();
        ArrayList<byte[]> data = new ArrayList<>();
        for (Uri uri : uris) {
            try {
                String mime = resolver.getType(uri);
                byte[] bytes = readAll(resolver, uri);
                String name = displayName(resolver, uri, fallbackName);
                String original = photos ? nativePictureType(bytes) : null;
                if (original != null) {
                    mime = original;
                } else if (photos) {
                    Bitmap bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.length);
                    if (bitmap != null) {
                        ByteArrayOutputStream jpeg = new ByteArrayOutputStream();
                        bitmap.compress(Bitmap.CompressFormat.JPEG, 90, jpeg);
                        bitmap.recycle();
                        bytes = jpeg.toByteArray();
                        mime = FileMediaCatalog.JPEG;
                        int dot = name.lastIndexOf('.');
                        name = (dot > 0 ? name.substring(0, dot) : name) + ".jpg";
                    }
                }
                names.add(name);
                mimes.add(mime == null ? "" : mime);
                data.add(bytes);
            } catch (IOException | RuntimeException | OutOfMemoryError e) {
                Log.w(TAG, "cannot read a picked item", e);
            }
        }
        nativePicked(id, names.toArray(new String[0]), mimes.toArray(new String[0]),
                data.toArray(new byte[0][]));
    }

    /**
     * Hands the camera's picture in {@code file} to native code as request {@code id}'s
     * answer (off the UI thread), its pixels upright, and deletes the file; nothing
     * when no picture was {@code taken} or the file holds none.
     */
    private static void readCapture(long id, File file, boolean taken, String name) {
        byte[] jpeg = null;
        if (taken) {
            try (InputStream in = new FileInputStream(file)) {
                jpeg = upright(readAll(in));
            } catch (IOException | RuntimeException | OutOfMemoryError e) {
                Log.w(TAG, "cannot read the camera's picture", e);
            }
        }
        file.delete();
        if (jpeg == null || jpeg.length == 0) {
            pickedNothing(id);
        } else {
            nativePicked(id, new String[] {name}, new String[] {FileMediaCatalog.JPEG},
                    new byte[][] {jpeg});
        }
    }

    /**
     * The camera's {@code jpeg} with its pixels upright: as it is when its EXIF
     * orientation is normal (or it has none), else decoded, turned and encoded again,
     * which leaves the tag out. Camera apps store the sensor's rows and say how to
     * turn them in a tag not every program reads. A picture that can't be decoded, or
     * is too large to turn in memory, stays as the camera wrote it.
     */
    private static byte[] upright(byte[] jpeg) throws IOException {
        if (jpeg.length == 0) {
            return jpeg;
        }
        int orientation = new ExifInterface(new ByteArrayInputStream(jpeg)).getAttributeInt(
                ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL);
        Matrix turn = new Matrix();
        switch (orientation) {
            case ExifInterface.ORIENTATION_FLIP_HORIZONTAL:
                turn.setScale(-1, 1);
                break;
            case ExifInterface.ORIENTATION_ROTATE_180:
                turn.setRotate(180);
                break;
            case ExifInterface.ORIENTATION_FLIP_VERTICAL:
                turn.setScale(1, -1);
                break;
            case ExifInterface.ORIENTATION_TRANSPOSE:
                turn.setRotate(90);
                turn.postScale(-1, 1);
                break;
            case ExifInterface.ORIENTATION_ROTATE_90:
                turn.setRotate(90);
                break;
            case ExifInterface.ORIENTATION_TRANSVERSE:
                turn.setRotate(270);
                turn.postScale(-1, 1);
                break;
            case ExifInterface.ORIENTATION_ROTATE_270:
                turn.setRotate(270);
                break;
            default:
                return jpeg;
        }
        try {
            Bitmap stored = BitmapFactory.decodeByteArray(jpeg, 0, jpeg.length);
            if (stored == null) {
                return jpeg;
            }
            Bitmap turned = Bitmap.createBitmap(
                    stored, 0, 0, stored.getWidth(), stored.getHeight(), turn, false);
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            turned.compress(Bitmap.CompressFormat.JPEG, 90, out);
            stored.recycle();
            turned.recycle();
            return out.toByteArray();
        } catch (OutOfMemoryError e) {
            Log.w(TAG, "the camera's picture is too large to turn", e);
            return jpeg;
        }
    }

    /**
     * Called by native code on its thread (clipboard.rs): {@code bytes}, a copied
     * picture of a type native code doesn't read (HEIC), as a JPEG, or as a PNG when
     * it has transparency; null when the system can't decode it either.
     */
    public static byte[] transcodePicture(byte[] bytes) {
        try {
            Bitmap bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.length);
            if (bitmap == null) {
                return null;
            }
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            bitmap.compress(bitmap.hasAlpha()
                    ? Bitmap.CompressFormat.PNG : Bitmap.CompressFormat.JPEG, 90, out);
            bitmap.recycle();
            return out.toByteArray();
        } catch (RuntimeException | OutOfMemoryError e) {
            Log.w(TAG, "cannot re-encode a copied picture", e);
            return null;
        }
    }

    /**
     * The bytes at {@code uri} as its provider gives them. Called by native code too,
     * on its thread, for a copied picture (clipboard.rs).
     */
    public static byte[] readAll(ContentResolver resolver, Uri uri) throws IOException {
        try (InputStream in = resolver.openInputStream(uri)) {
            if (in == null) {
                throw new IOException("no stream for " + uri);
            }
            return readAll(in);
        }
    }

    /** What is left of {@code in}. */
    private static byte[] readAll(InputStream in) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buffer = new byte[64 * 1024];
        for (int n; (n = in.read(buffer)) > 0; ) {
            out.write(buffer, 0, n);
        }
        return out.toByteArray();
    }

    /** The item's name as its provider shows it, else {@code fallback}. */
    private static String displayName(ContentResolver resolver, Uri uri, String fallback) {
        try (Cursor cursor = resolver.query(
                uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                String name = cursor.getString(0);
                if (name != null && !name.isEmpty()) {
                    return name;
                }
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot name an item", e);
        }
        return fallback;
    }

    /** Hands a VIEW intent's link to native code, once per delivery (UI thread). */
    private void forwardUrl(Intent intent) {
        if (intent == null || intent == forwarded
                || !Intent.ACTION_VIEW.equals(intent.getAction())
                || (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) {
            return;
        }
        Uri data = intent.getData();
        if (data == null) {
            return;
        }
        forwarded = intent;
        String url = data.toString();
        if (nativeReady) {
            nativeOpenUrl(url);
        } else {
            pendingUrl = url;
        }
    }

    /**
     * Hands native code the text a SEND or SEND_MULTIPLE intent shares and copies
     * of its files in the cache, once per delivery (UI thread; the copying runs
     * off it).
     */
    private void forwardReceived(Intent intent) {
        if (intent == null || intent == forwarded
                || (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) {
            return;
        }
        String action = intent.getAction();
        boolean multiple = Intent.ACTION_SEND_MULTIPLE.equals(action);
        if (!multiple && !Intent.ACTION_SEND.equals(action)) {
            return;
        }
        forwarded = intent;
        ArrayList<Uri> stream = new ArrayList<>();
        String extra = null;
        // The sender's extras may hold anything: only text and links are taken.
        try {
            extra = ReceivedShare.text(intent.getCharSequenceExtra(Intent.EXTRA_TEXT));
            if (multiple) {
                ArrayList<Uri> items = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
                if (items != null) {
                    for (Object item : items) {
                        if (item instanceof Uri) {
                            stream.add((Uri) item);
                        }
                    }
                }
            } else {
                Object item = intent.getParcelableExtra(Intent.EXTRA_STREAM);
                if (item instanceof Uri) {
                    stream.add((Uri) item);
                }
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot read a share's stream", e);
        }
        final String text = extra;
        final String type = intent.getType();
        ArrayList<Uri> clip = new ArrayList<>();
        ClipData data = intent.getClipData();
        // Text's clip is only the picture its share sheet previews it with.
        if (data != null && !ReceivedShare.isText(type)) {
            for (int i = 0; i < data.getItemCount(); i++) {
                clip.add(data.getItemAt(i).getUri());
            }
        }
        final ArrayList<Uri> uris = ReceivedShare.items(stream, clip);
        if (uris.isEmpty()) {
            if (text == null) {
                Log.w(TAG, "a share carried no items");
            } else {
                deliverReceived(new String[0], text);
            }
            return;
        }
        new Thread(() -> copyReceived(uris, type, text), "stencil-share").start();
    }

    /** Hands a share to native code, now or once it is ready (UI thread). */
    private void deliverReceived(String[] paths, String text) {
        if (nativeReady) {
            nativeReceived(paths, text);
        } else {
            pendingReceived.add(() -> nativeReceived(paths, text));
        }
    }

    /**
     * Copies the shared images and text files at {@code uris} (the intent's type
     * {@code type}) into a new share directory and hands their paths and the
     * share's {@code text} (null: none) to native code on the UI thread; items that
     * cannot be read are left out, and nothing is handed over when none could and
     * there is no text.
     */
    private void copyReceived(ArrayList<Uri> uris, String type, String text) {
        ContentResolver resolver = getContentResolver();
        PackageManager packages = getPackageManager();
        String own = getPackageName();
        File dir;
        try {
            dir = ReceivedShare.newShareDir(
                    new File(getCacheDir(), ReceivedShare.DIR), System.currentTimeMillis());
        } catch (IOException e) {
            Log.w(TAG, "cannot keep a share", e);
            return;
        }
        HashSet<String> taken = new HashSet<>();
        ArrayList<String> paths = new ArrayList<>();
        for (Uri uri : uris) {
            // A file link, or one to Tern's own providers, would have Tern send
            // its private files on the sender's behalf.
            if (!ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())) {
                Log.w(TAG, "a share item is no content link");
                continue;
            }
            File file = null;
            try {
                ProviderInfo provider = packages.resolveContentProvider(uri.getAuthority(), 0);
                if (provider != null && own.equals(provider.packageName)) {
                    Log.w(TAG, "a share item is Tern's own");
                    continue;
                }
                String mime = FileMedia.offered(resolver.getType(uri), type);
                if (mime != null && !FileMedia.image(mime) && !ReceivedShare.isText(mime)) {
                    Log.w(TAG, "a share item is no image or text: " + mime);
                    continue;
                }
                String extension = FileMedia.extension(mime);
                file = new File(dir, ReceivedShare.fileName(
                        displayName(resolver, uri, null), extension, taken));
                try (InputStream in = resolver.openInputStream(uri)) {
                    if (in == null) {
                        throw new IOException("no stream for a share item");
                    }
                    ReceivedShare.copy(in, file);
                }
                paths.add(file.getAbsolutePath());
            } catch (IOException | RuntimeException e) {
                Log.w(TAG, "cannot read a share item", e);
                if (file != null) {
                    file.delete();
                }
            }
        }
        if (paths.isEmpty()) {
            dir.delete();
            if (text == null) {
                return;
            }
        }
        final String[] received = paths.toArray(new String[0]);
        runOnUiThread(() -> deliverReceived(received, text));
    }

    /**
     * Called by native code on the UI thread once nativeOpenUrl and nativeReceived
     * are registered.
     */
    public void nativeReady() {
        nativeReady = true;
        if (pendingUrl != null) {
            String url = pendingUrl;
            pendingUrl = null;
            nativeOpenUrl(url);
        }
        for (Runnable deliver : pendingReceived) {
            deliver.run();
        }
        pendingReceived.clear();
    }

    /**
     * Hands the id of the notification whose tap delivered {@code intent} to native
     * code, or the answer of the live update's button that did, once per delivery
     * (UI thread).
     */
    private void forwardClick(Intent intent) {
        if (intent == null
                || (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) {
            return;
        }
        if (StencilNotifications.ACTION_OPEN.equals(intent.getAction())) {
            String id = intent.getStringExtra(StencilNotifications.EXTRA_ID);
            if (id == null) {
                return;
            }
            if (clicksReady) {
                nativeNotificationClicked(id, null);
            } else {
                pendingClick = id;
            }
        } else if (LiveUpdate.ACTION_ANSWER.equals(intent.getAction())) {
            String grant = intent.getStringExtra(LiveUpdate.EXTRA_GRANT);
            String ask = intent.getStringExtra(LiveUpdate.EXTRA_ASK);
            String answer = intent.getStringExtra(LiveUpdate.EXTRA_ANSWER);
            if (grant == null || ask == null || answer == null) {
                return;
            }
            if (clicksReady) {
                nativeLiveUpdateAnswer(grant, ask, answer);
            } else {
                pendingAnswer = new String[] {grant, ask, answer};
            }
        }
    }

    /**
     * Called by native code on the UI thread once nativeNotificationClicked and
     * nativeLiveUpdateAnswer are registered.
     */
    public void notificationClicksReady() {
        clicksReady = true;
        if (pendingClick != null) {
            String id = pendingClick;
            pendingClick = null;
            nativeNotificationClicked(id, null);
        }
        if (pendingAnswer != null) {
            String[] answer = pendingAnswer;
            pendingAnswer = null;
            nativeLiveUpdateAnswer(answer[0], answer[1], answer[2]);
        }
    }

    /**
     * NotificationReceiver's report (UI thread) that button {@code action} of the
     * notification {@code id} was pressed: whether native code took it. It runs
     * only under the activity, so a process the broadcast started has none to tell.
     */
    static boolean notificationButton(String id, String action) {
        if (!clicksReady) {
            return false;
        }
        nativeNotificationClicked(id, action);
        return true;
    }

    /**
     * Called by native code on its thread: StencilNotifications.post for this
     * activity, with its arguments and answer.
     */
    public boolean postNotification(String id, String title, String subtitle, String body,
            String[] actionIds, String[] actionLabels, boolean[] actionUnlock, boolean silent,
            String channelId, String channelName, boolean urgent) {
        return StencilNotifications.post(this, id, title, subtitle, body, actionIds, actionLabels,
                actionUnlock, silent, channelId, channelName, urgent);
    }

    /** Called by native code on its thread: takes the notification {@code id} away. */
    public void removeNotification(String id) {
        StencilNotifications.remove(this, id);
    }

    /**
     * Called by native code on its thread: asks the user to allow notifications
     * unless that is answered.
     */
    public void requestNotificationPermission() {
        StencilNotifications.request(this);
    }

    /** Called by native code on its thread: whether a live update would show. */
    public boolean liveUpdatesEnabled() {
        return LiveUpdate.enabled(this);
    }

    /**
     * Called by native code on its thread: LiveUpdate.show for this activity, with
     * its arguments and answer.
     */
    public int showLiveUpdate(String grant, String state, boolean alert) {
        return LiveUpdate.show(this, grant, state, alert, StencilActivity::liveLabel);
    }

    /**
     * Called by native code on its thread: LiveUpdate.end for this activity, with
     * its arguments.
     */
    public void endLiveUpdate(String grant, String state, long seconds) {
        LiveUpdate.end(this, grant, state, seconds, StencilActivity::liveLabel);
    }

    /**
     * Whether the user is in the app: it shows the agents itself then, and what a
     * host pushes for a live update is not shown (LiveUpdate.pushed). False in a
     * process the system started for a message, which has no activity.
     */
    static boolean inFront() {
        return resumed;
    }

    /**
     * Called by native code on its thread: asks the push service for this app's
     * registration token. The answer, and every later token, goes to pushToken.
     *
     * The messaging service, and Firebase with it, is in the APK only when
     * tools/android/build.sh was given a Firebase project: this class is built
     * either way, so it reaches the service by name.
     */
    public void registerPush() {
        pushWanted = true;
        try {
            Class.forName(PUSH_SERVICE).getDeclaredMethod("requestToken", Context.class)
                    .invoke(null, getApplicationContext());
        } catch (ClassNotFoundException absent) {
            pushToken(null, getString(R.string.push_unavailable));
        } catch (ReflectiveOperationException error) {
            Throwable cause = error.getCause() != null ? error.getCause() : error;
            Log.w(TAG, "cannot ask for the push token", cause);
            pushToken(null, getString(R.string.push_failed, cause.getMessage()));
        }
    }

    /**
     * The push service's answer for native code: the registration {@code token}, or
     * null and why there is none. Dropped until native code asked (registerPush): a
     * process the system started for a message has none to tell, and the app asks
     * again when it next runs.
     */
    static void pushToken(String token, String error) {
        if (pushWanted) {
            nativePushToken(token, error);
        }
    }

    /**
     * Called by native code on its thread: replaces the keys the messaging service
     * opens pushed notifications with (PushStore.setKeys). Whether they were stored.
     */
    public boolean setPushKeys(String[] grants, byte[] keys, String[] hosts) {
        try {
            pushStore(this).setKeys(grants, keys, hosts);
            return true;
        } catch (IOException error) {
            Log.w(TAG, "cannot store the push keys", error);
            return false;
        }
    }

    /**
     * The app's push keys and seqs: private to the app, and in the directory the
     * system leaves out of backups and device transfers, as a key opens only what
     * is pushed to this phone.
     */
    static PushStore pushStore(Context context) {
        return new PushStore(new File(context.getNoBackupFilesDir(), "push"));
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions,
            int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == StencilNotifications.PERMISSION_REQUEST) {
            StencilNotifications.answered(this, grantResults);
        } else if (requestCode == CAPTURE_PERMISSION && pickRequest != 0
                && pickAwaits == CAPTURE_PERMISSION) {
            // No results at all is a dialog the system took away: no picture either.
            if (grantResults.length > 0
                    && grantResults[0] == PackageManager.PERMISSION_GRANTED) {
                capture();
            } else {
                endPick();
            }
        }
    }

    /**
     * Called on the UI thread with the same preference as the native surface: {@code hz},
     * and the id of the display's mode at that rate and the resolution shown (0 for none).
     */
    public void setPreferredRefreshRate(float hz, int mode) {
        // One UI leaves the window at 60 Hz with only a rate asked for. A mode id takes the
        // rate's place and can hold the display at it, so other devices get the rate alone.
        if (!"samsung".equalsIgnoreCase(Build.MANUFACTURER)) {
            mode = 0;
        }
        Window window = getWindow();
        WindowManager.LayoutParams params = window.getAttributes();
        if (params.preferredRefreshRate != hz || params.preferredDisplayModeId != mode) {
            params.preferredRefreshRate = hz;
            params.preferredDisplayModeId = mode;
            window.setAttributes(params);
        }
    }

    /** Called by native code on the UI thread once the first native frame presented. */
    public void firstFramePresented() {
        presented = true;
        getWindow().getDecorView().invalidate();
    }

    /**
     * The launcher {@code <activity-alias>}es declared for this activity, enabled or
     * not, found through {@link PackageManager} so the platform layer stays app-agnostic.
     */
    private ArrayList<ComponentName> launcherAliases() {
        String pkg = getPackageName();
        Intent query = new Intent(Intent.ACTION_MAIN);
        query.addCategory(Intent.CATEGORY_LAUNCHER);
        query.setPackage(pkg);
        ArrayList<ComponentName> aliases = new ArrayList<>();
        for (ResolveInfo info : getPackageManager()
                .queryIntentActivities(query, PackageManager.MATCH_DISABLED_COMPONENTS)) {
            if (info.activityInfo != null && info.activityInfo.name.startsWith(pkg + ".Launcher")) {
                aliases.add(new ComponentName(pkg, info.activityInfo.name));
            }
        }
        return aliases;
    }

    /**
     * Switches the active launcher {@code <activity-alias>} to {@code ".Launcher" + name}
     * (or {@code ".LauncherDefault"} when {@code name} is empty). Returns null once
     * switched, else why it could not.
     */
    public String setAppIcon(String name) {
        try {
            PackageManager pm = getPackageManager();
            String pkg = getPackageName();
            String suffix = (name == null || name.isEmpty()) ? "Default" : name;
            ComponentName want = new ComponentName(pkg, pkg + ".Launcher" + suffix);
            ArrayList<ComponentName> aliases = launcherAliases();
            if (!aliases.contains(want)) {
                return "no launcher alias named " + suffix;
            }
            // The wanted alias first, so the launcher never sees none.
            if (pm.getComponentEnabledSetting(want) != PackageManager.COMPONENT_ENABLED_STATE_ENABLED) {
                pm.setComponentEnabledSetting(
                        want,
                        PackageManager.COMPONENT_ENABLED_STATE_ENABLED,
                        PackageManager.DONT_KILL_APP);
            }
            for (ComponentName other : aliases) {
                if (!other.equals(want)
                        && pm.getComponentEnabledSetting(other)
                                != PackageManager.COMPONENT_ENABLED_STATE_DISABLED) {
                    pm.setComponentEnabledSetting(
                            other,
                            PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                            PackageManager.DONT_KILL_APP);
                }
            }
            return null;
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot switch launcher icon", e);
            return e.toString();
        }
    }

    /** The name {@link #setAppIcon} switched to last, or null for the default icon. */
    public String alternateAppIcon() {
        PackageManager pm = getPackageManager();
        String prefix = getPackageName() + ".Launcher";
        for (ComponentName alias : launcherAliases()) {
            // The manifest enables only the default alias, so an alternate is
            // active only when it was enabled explicitly.
            String name = alias.getClassName().substring(prefix.length());
            if (!name.equals("Default")
                    && pm.getComponentEnabledSetting(alias)
                            == PackageManager.COMPONENT_ENABLED_STATE_ENABLED) {
                return name;
            }
        }
        return null;
    }

    /**
     * Called on the UI thread; an unchanged session never restarts composition. Native
     * code starts a new generation when {@code raw} (raw keys) or {@code secret} (a
     * password input) changes, so the input method reads the new input type.
     */
    public void setTextInput(long nextGeneration, boolean enabled, boolean showKeyboard,
            boolean raw, boolean secret) {
        rawKeys = raw;
        secretKeys = secret;
        boolean restart = generation != nextGeneration || inputEnabled != enabled;
        if (!restart && keyboardRequested == showKeyboard && !showKeyboard) {
            return;
        }
        if (restart && editor != null) {
            editor.cancelConnection();
        }
        if (generation != nextGeneration) {
            lastSeq = 0;
        }
        generation = nextGeneration;
        inputEnabled = enabled;
        keyboardRequested = showKeyboard;
        if (editor != null) {
            applyTextInput(restart);
        }
    }

    /**
     * Called by native code on the UI thread, ahead of the setTextInput that starts
     * its generation, and whenever the focused field ({@code text}, null for none),
     * its selection (UTF-16 {@code anchor} and {@code focus}) or the last edit native
     * code handled ({@code ack}) changed. Reports missing edits this side applied
     * already are stale; otherwise the field is native code's: other text is an
     * outside change (the program reformatted it, recalled history, a send cleared
     * it) that restarts the input method, another selection moves its own.
     */
    public void setTextField(long session, long ack, String text, int anchor, int focus,
            boolean autocorrect, boolean live) {
        try {
            boolean nextProse = text == null && autocorrect;
            boolean proseChanged = prose != nextProse;
            prose = nextProse;
            if (session != generation) {
                field = text == null ? null
                        : new FieldMirror(session, text, anchor, focus, autocorrect, live);
                return;
            }
            if (field == null && text == null) {
                if (proseChanged) {
                    // The input method reads the new input type.
                    replaceField(null);
                }
                return;
            }
            if (field == null || text == null || field.autocorrect != autocorrect) {
                // Another kind of connection: mirroring or not, prose or not.
                replaceField(text == null ? null
                        : new FieldMirror(session, text, anchor, focus, autocorrect, live));
                return;
            }
            if (ack < lastSeq) {
                return;
            }
            boolean moved = anchor != field.nativeAnchor || focus != field.nativeFocus;
            if (!field.nativeText().equals(text) || (moved && field.replaced != null)) {
                replaceField(new FieldMirror(session, text, anchor, focus, autocorrect, live));
                return;
            }
            field.live = live;
            if (moved) {
                BaseInputConnection.removeComposingSpans(field.text);
                field.nativeAnchor = anchor;
                field.nativeFocus = focus;
                Selection.setSelection(field.text, anchor, focus);
                if (editor != null) {
                    editor.selectionChanged();
                }
            } else if (live && field.replaced != null) {
                // The owner's policy can arrive after the IME has started the word.
                field.flatten();
                field.syncSelection();
            }
        } catch (RuntimeException e) {
            Log.e(TAG, "cannot mirror the text field", e);
        }
    }

    /** Mirrors {@code next} instead, in a new input connection. */
    private void replaceField(FieldMirror next) {
        // The old connection's composition ends in native code with it.
        if (editor != null) {
            editor.cancelConnection();
        }
        field = next;
        if (editor != null && inputEnabled && editor.hasFocus()) {
            inputMethodManager().restartInput(editor);
        }
    }

    /** Sends edit {@code kind} of generation {@code session} to native code, numbered. */
    private void send(long session, int kind, String text, int start, int end) {
        long seq = ++nextSeq;
        if (session == generation) {
            lastSeq = seq;
        }
        nativeEdit(session, seq, kind, text, start, end);
    }

    /**
     * Called by native code on the UI thread: the floating text toolbar beside
     * window pixels {@code left..right, top..bottom} offering the items given, until
     * a pick, hideEditMenu or the system closes it.
     */
    public void showEditMenu(float left, float top, float right, float bottom, boolean cut,
            boolean copy, boolean paste, boolean selectAll) {
        if (nativeContent == null) {
            return;
        }
        try {
            int[] origin = new int[2];
            nativeContent.getLocationInWindow(origin);
            editMenuRect.set((int) Math.floor(left) - origin[0], (int) Math.floor(top) - origin[1],
                    (int) Math.ceil(right) - origin[0], (int) Math.ceil(bottom) - origin[1]);
            menuCut = cut;
            menuCopy = copy;
            menuPaste = paste;
            menuSelectAll = selectAll;
            if (editMenu != null) {
                editMenu.invalidate();
                editMenu.invalidateContentRect();
            } else {
                editMenu = nativeContent.startActionMode(new EditMenu(), ActionMode.TYPE_FLOATING);
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot show the edit menu", e);
        }
    }

    /** Called by native code on the UI thread: closes the edit menu if it shows. */
    public void hideEditMenu() {
        if (editMenu != null) {
            ActionMode menu = editMenu;
            editMenu = null;
            menu.finish();
        }
    }

    /**
     * Called by native code on the UI thread: magnifies the window around window
     * pixel {@code (x, y)} above it ({@code shown}), or stops. Best effort: some
     * windows cannot be copied from.
     */
    public void showLoupe(boolean shown, float x, float y) {
        try {
            if (!shown) {
                if (loupe != null) {
                    loupe.dismiss();
                }
                return;
            }
            if (loupe == null) {
                loupe = Build.VERSION.SDK_INT >= 29 ? new Magnifier.Builder(nativeSurface).build()
                        : newMagnifier(nativeSurface);
            }
            loupe.show(x, y);
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot show the loupe", e);
        }
    }

    /** Android 9's magnifier, which only its constructor builds. */
    @SuppressWarnings("deprecation")
    private static Magnifier newMagnifier(View view) {
        return new Magnifier(view);
    }

    /** The system's floating text toolbar as the edit menu: Cut, Copy, Paste, Select all. */
    private final class EditMenu extends ActionMode.Callback2 {
        private void fill(Menu menu) {
            menu.clear();
            int order = 0;
            if (menuCut) {
                add(menu, android.R.id.cut, order++, android.R.string.cut);
            }
            if (menuCopy) {
                add(menu, android.R.id.copy, order++, android.R.string.copy);
            }
            if (menuPaste) {
                add(menu, android.R.id.paste, order++, android.R.string.paste);
            }
            if (menuSelectAll) {
                add(menu, android.R.id.selectAll, order, android.R.string.selectAll);
            }
        }

        private void add(Menu menu, int id, int order, int title) {
            menu.add(Menu.NONE, id, order, title).setShowAsAction(MenuItem.SHOW_AS_ACTION_ALWAYS);
        }

        @Override
        public boolean onCreateActionMode(ActionMode mode, Menu menu) {
            fill(menu);
            return true;
        }

        @Override
        public boolean onPrepareActionMode(ActionMode mode, Menu menu) {
            fill(menu);
            return true;
        }

        @Override
        public boolean onActionItemClicked(ActionMode mode, MenuItem item) {
            nativeEdit(MENU_SESSION, 0, COMMAND, "", item.getItemId(), 0);
            mode.finish();
            return true;
        }

        @Override
        public void onDestroyActionMode(ActionMode mode) {
            if (editMenu == mode) {
                editMenu = null;
            }
        }

        @Override
        public void onGetContentRect(ActionMode mode, View view, Rect outRect) {
            outRect.set(editMenuRect);
        }
    }

    private InputMethodManager inputMethodManager() {
        return (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
    }

    private void focusEditor(InputMethodManager manager) {
        editor.setFocusableInTouchMode(true);
        editor.requestFocus();
        manager.restartInput(editor);
    }

    private void applyTextInput(boolean restart) {
        if (surfaceStack.hasFocus()) {
            // The page owns its own input connection, even if the native field
            // just blurred and would normally dismiss the keyboard.
            editor.setFocusable(false);
            return;
        }
        InputMethodManager manager = inputMethodManager();
        if (inputEnabled) {
            if (restart || !editor.hasFocus()) {
                focusEditor(manager);
            }
            if (keyboardRequested) {
                // A new view/connection may not yet be attached or served by the IME.
                editor.post(() -> {
                    if (inputEnabled && keyboardRequested
                            && editor.hasFocus() && editor.hasWindowFocus()) {
                        inputMethodManager().showSoftInput(editor, InputMethodManager.SHOW_IMPLICIT);
                    }
                });
            } else {
                manager.hideSoftInputFromWindow(editor.getWindowToken(), 0);
            }
        } else {
            editor.cancelConnection();
            editor.setFocusable(false);
            editor.clearFocus();
            if (restart) {
                nativeContent.requestFocus();
                manager.restartInput(editor);
            }
            manager.hideSoftInputFromWindow(editor.getWindowToken(), 0);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        if (hasFocus) {
            secureKeyboard = secureKeyboardOn();
        }
        if (!hasFocus && editor != null) {
            editor.cancelConnection();
        }
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus && editor != null && inputEnabled) {
            applyTextInput(true);
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        resumed = true;
        webViews.setPaused(false);
    }

    @Override
    protected void onPause() {
        resumed = false;
        webViews.setPaused(true);
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        webViews.destroyAll();
        if (editor != null) {
            editor.cancelConnection();
        }
        hideEditMenu();
        if (loupe != null) {
            loupe.dismiss();
        }
        inputEnabled = false;
        keyboardRequested = false;
        if (shareReceiver != null) {
            unregisterReceiver(shareReceiver);
            shareReceiver = null;
        }
        super.onDestroy();
    }

    private final class EditorView extends View {
        private Connection connection;

        EditorView() {
            super(StencilActivity.this);
            setTag("stencil-input");
            setFocusable(false);
            setWillNotDraw(true);
            setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS);
            setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS);
        }

        @Override
        public boolean onTouchEvent(MotionEvent event) {
            return false;
        }

        @Override
        public boolean onCheckIsTextEditor() {
            return inputEnabled;
        }

        @Override
        public InputConnection onCreateInputConnection(EditorInfo info) {
            if (!inputEnabled || !hasFocus() || !hasWindowFocus()) {
                return null;
            }
            info.imeOptions = EditorInfo.IME_ACTION_NONE | EditorInfo.IME_FLAG_NO_EXTRACT_UI
                    | EditorInfo.IME_FLAG_NO_FULLSCREEN
                    | (secretKeys ? EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING : 0);
            info.initialCapsMode = 0;
            FieldMirror mirror = field != null && field.session == generation ? field : null;
            if (mirror == null) {
                info.inputType = secretKeys ? SECRET_INPUT_TYPE
                        : editorInputType(rawKeys, prose, secureKeyboard);
                info.initialSelStart = ORIGIN;
                info.initialSelEnd = ORIGIN;
                connection = new EditorConnection(this, generation, prose && !rawKeys);
                return connection;
            }
            // Prose takes suggestions and autocorrection; commands and code don't; a
            // secret is a password.
            info.inputType = secretKeys ? SECRET_INPUT_TYPE
                    : InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                            | (mirror.autocorrect ? InputType.TYPE_TEXT_FLAG_AUTO_CORRECT
                                    : InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
            info.initialSelStart = Selection.getSelectionStart(mirror.text);
            info.initialSelEnd = Selection.getSelectionEnd(mirror.text);
            if (Build.VERSION.SDK_INT >= 30) {
                info.setInitialSurroundingText(mirror.text);
            }
            connection = new FieldConnection(this, mirror);
            return connection;
        }

        @Override
        protected void onFocusChanged(boolean focused, int direction, Rect previous) {
            if (!focused) {
                cancelConnection();
            }
            super.onFocusChanged(focused, direction, previous);
            if (!focused) {
                // Resizing for a different keyboard can clear Android view focus
                // while the native field stays focused. Restore it after layout,
                // without showing a keyboard the user may have just dismissed.
                post(() -> {
                    if (inputEnabled && hasWindowFocus() && !hasFocus()
                            && !surfaceStack.hasFocus()) {
                        focusEditor(inputMethodManager());
                    }
                });
            }
        }

        void cancelConnection() {
            // On blur, the IME may still be using the predecessor of the latest connection.
            if (field != null && field.composing != null && field.composing != connection) {
                field.composing.cancel();
            }
            if (connection != null) {
                connection.cancel();
                connection = null;
            }
        }

        /** The mirrored field's selection moved outside the input method's edits. */
        void selectionChanged() {
            if (connection instanceof FieldConnection) {
                connection.updateSelection();
            }
        }
    }

    /**
     * An input connection of one generation of native text input: it reaches native
     * code while that generation is current and its view has focus.
     */
    private abstract class Connection extends BaseInputConnection {
        final EditorView view;
        final long session;
        private boolean valid = true;
        private int batchDepth;
        private boolean selectionDirty;

        Connection(EditorView view, long session) {
            super(view, true);
            this.view = view;
            this.session = session;
        }

        boolean isCurrent() {
            // Android may ask for a new connection without serving it yet.
            // The previous one remains usable until closeConnection or blur.
            return valid && inputEnabled && session == generation;
        }

        final boolean isActive() {
            return isCurrent() && view.hasFocus() && view.hasWindowFocus();
        }

        /** Invalidates the connection: nothing it gets later reaches native code. */
        void cancel() {
            valid = false;
            selectionDirty = false;
            batchDepth = 0;
        }

        /** Tells the input method where the selection and composition are now. */
        abstract void reportSelection();

        /** Tells the input method the selection once no batch edit is open. */
        final void updateSelection() {
            selectionDirty = true;
            if (batchDepth == 0) {
                reportSelection();
                selectionDirty = false;
            }
        }

        final void send(int kind, String text, int start, int end) {
            StencilActivity.this.send(session, kind, text, start, end);
        }

        @Override
        public void closeConnection() {
            // BaseInputConnection closes by finishing composition: invalidate first so
            // losing focus/restarting input never commits into the next native field.
            cancel();
            super.closeConnection();
        }

        @Override
        public boolean beginBatchEdit() {
            if (!isActive()) {
                return false;
            }
            batchDepth++;
            return true;
        }

        @Override
        public boolean endBatchEdit() {
            if (!isActive() || batchDepth == 0) {
                return false;
            }
            batchDepth--;
            if (batchDepth == 0 && selectionDirty) {
                updateSelection();
            }
            return batchDepth > 0;
        }

        @Override
        public boolean performEditorAction(int actionCode) {
            if (!isActive()) {
                return false;
            }
            finishComposingText();
            // BaseInputConnection supplies Enter down/up through our sendKeyEvent.
            return super.performEditorAction(actionCode);
        }
    }

    /**
     * The input type of a connection to an input taking a secret: a password, which
     * keyboards type without composing, suggesting or learning words, and draw as such.
     */
    static final int SECRET_INPUT_TYPE = InputType.TYPE_CLASS_TEXT
            | InputType.TYPE_TEXT_VARIATION_PASSWORD | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;

    /**
     * The input type of the connection where native code reports no field (a
     * terminal's cells). Raw keys ({@code raw}: the input takes no input method) ask
     * for a visible password: keyboards then commit each key as it is typed, with no
     * word held back as a composition until it is finished, no suggestions and no
     * autocorrection, as terminals read keys. Where that would open Xiaomi's Secure
     * Keyboard instead of the user's ({@code secureKeyboard}), they ask for key events
     * alone, a type that keyboard leaves to the user's. Otherwise the keyboard may
     * compose (an input method's languages, gesture typing) but suggests nothing it
     * could not replace: only the text being typed is mirrored. Where a program reads
     * sentences ({@code prose}) it suggests and corrects words too: a correction
     * replaces the composition, or the last words committed (see EditorConnection).
     */
    static int editorInputType(boolean raw, boolean prose, boolean secureKeyboard) {
        if (raw && secureKeyboard) {
            return InputType.TYPE_NULL;
        }
        int variation = raw ? InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD : 0;
        return InputType.TYPE_CLASS_TEXT | variation | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                | (prose && !raw ? InputType.TYPE_TEXT_FLAG_AUTO_CORRECT
                        : InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
    }

    /**
     * This system is a MIUI or HyperOS that opens Xiaomi's Secure Keyboard for every
     * password input, visible ones included: its input method service does where the
     * property is set, except in global builds. The property alone does not tell: other
     * systems for Xiaomi's phones (LineageOS) set it too, without Xiaomi's classes.
     */
    private static final boolean HAS_SECURE_KEYBOARD = hasSecureKeyboard();

    private static boolean hasSecureKeyboard() {
        try {
            return !Class.forName("miui.os.Build").getField("IS_GLOBAL_BUILD").getBoolean(null)
                    && "1".equals(Class.forName("android.os.SystemProperties")
                            .getMethod("get", String.class)
                            .invoke(null, "ro.miui.has_security_keyboard"));
        } catch (ReflectiveOperationException e) {
            return false;
        }
    }

    /** Password inputs open Xiaomi's Secure Keyboard: it is on unless the user turned it off. */
    private boolean secureKeyboardOn() {
        if (!HAS_SECURE_KEYBOARD) {
            return false;
        }
        try {
            return Settings.Secure.getInt(getContentResolver(), "enable_miui_security_ime", 1) != 0;
        } catch (SecurityException e) {
            // Android refuses apps the settings it hides; whether Xiaomi hides its own
            // is up to the build.
            return true;
        }
    }

    /** The edit kind of key event {@code event}, or -1 for none. */
    private static int keyKind(KeyEvent event) {
        if (event.getAction() == KeyEvent.ACTION_DOWN) {
            return event.getRepeatCount() == 0 ? KEY_DOWN : KEY_REPEAT;
        }
        return event.getAction() == KeyEvent.ACTION_UP ? KEY_UP : -1;
    }

    /** The character key event {@code event} types, ignoring Ctrl; "" for none. */
    private static String keyText(KeyEvent event) {
        int codePoint = event.getUnicodeChar();
        if (Character.isISOControl(codePoint) && event.isCtrlPressed()) {
            codePoint = event.getUnicodeChar(event.getMetaState() & ~KeyEvent.META_CTRL_MASK);
        }
        return Character.isValidCodePoint(codePoint) && !Character.isISOControl(codePoint)
                ? new String(Character.toChars(codePoint)) : "";
    }

    /** The context menu action {@code id} as a COMMAND edit, or -1 for none. */
    private static int contextCommand(int id) {
        switch (id) {
            case android.R.id.copy:
            case android.R.id.cut:
            case android.R.id.paste:
            case android.R.id.selectAll:
                return id;
            case android.R.id.pasteAsPlainText:
                // Terminals and native fields only take plain text anyway.
                return android.R.id.paste;
            default:
                return -1;
        }
    }

    /** {@code offset}, moved back off the low half of a surrogate pair in {@code text}. */
    private static int floorUnit(CharSequence text, int offset) {
        if (offset > 0 && offset < text.length()
                && Character.isHighSurrogate(text.charAt(offset - 1))
                && Character.isLowSurrogate(text.charAt(offset))) {
            return offset - 1;
        }
        return offset;
    }

    /** {@code offset}, moved forward off the low half of a surrogate pair in {@code text}. */
    private static int ceilUnit(CharSequence text, int offset) {
        return floorUnit(text, offset) == offset ? offset : offset + 1;
    }

    /**
     * The input connection where native code reports no field (terminals): its
     * editable mirrors only the text being composed, and the input method's view
     * of the text around it is made up (see ORIGIN and COMMITTED_TAIL).
     */
    private final class EditorConnection extends Connection {
        private final Editable composing = Editable.Factory.getInstance().newEditable("");
        // The latest text this connection committed (at most COMMITTED_TAIL UTF-16
        // units), ending where the editable starts. Input methods count deletions in
        // text they committed even though the editable never shows it; their units
        // convert to characters over it, so deleting one emoji is one native
        // Backspace. It is also the text before the cursor they read, re-mark and
        // replace (Gboard autocorrects a word typed without composing that way). It
        // starts after the last line break: the program took that line on Return.
        private final StringBuilder committed = new StringBuilder();
        // Where the editable starts in the input method's offsets (UTF-16 units):
        // ORIGIN plus what this connection committed, less what it deleted.
        // Selections are reported and offsets taken in these coordinates, as in
        // a whole document.
        private int base = ORIGIN;
        private boolean preeditReported;
        // Return the input method sent while it still composed (kind, key code,
        // meta state of each event), held until the composition ends.
        private final ArrayList<int[]> heldReturn = new ArrayList<>();
        // Where a program reads prose, input methods tidy the text around a word: Gboard
        // took the PADs before the first one for stray spaces and deleted all it had read
        // with the word, as many Backspaces in the program's own text. One PAD stands for
        // that text there, and a deletion of known text ends where that starts.
        private final boolean sentences;

        EditorConnection(EditorView view, long session, boolean sentences) {
            super(view, session);
            this.sentences = sentences;
            Selection.setSelection(composing, 0);
        }

        @Override
        public Editable getEditable() {
            return isActive() ? composing : null;
        }

        private void clearComposing() {
            composing.clear();
            composing.clearSpans();
            Selection.setSelection(composing, 0);
        }

        @Override
        void cancel() {
            if (isCurrent() && preeditReported) {
                send(PREEDIT, "", 0, 0);
            }
            super.cancel();
            preeditReported = false;
            heldReturn.clear();
            clearComposing();
        }

        @Override
        void reportSelection() {
            int candidatesStart = getComposingSpanStart(composing);
            int candidatesEnd = getComposingSpanEnd(composing);
            inputMethodManager().updateSelection(view,
                    base + Selection.getSelectionStart(composing),
                    base + Selection.getSelectionEnd(composing),
                    candidatesStart < 0 ? -1 : base + candidatesStart,
                    candidatesEnd < 0 ? -1 : base + candidatesEnd);
        }

        private void reportPreedit() {
            send(PREEDIT, composing.toString(),
                    Selection.getSelectionStart(composing), Selection.getSelectionEnd(composing));
            preeditReported = composing.length() != 0;
            if (!preeditReported) {
                releaseReturn();
            }
            updateSelection();
        }

        private void commit(String text) {
            clearComposing();
            preeditReported = false;
            send(PREEDIT, "", 0, 0);
            if (!text.isEmpty()) {
                send(COMMIT, text, 0, 0);
                remember(text);
            }
            releaseReturn();
            updateSelection();
        }

        /**
         * Adds {@code text}, which native code got before the editable, to the
         * committed tail; the editable then starts after it.
         */
        private void remember(String text) {
            base += text.length();
            committed.append(text);
            int line = committed.lastIndexOf("\n") + 1;
            if (line > 0) {
                committed.delete(0, line);
            }
            int excess = committed.length() - COMMITTED_TAIL;
            if (excess > 0) {
                // Never keep the low half of a surrogate pair at the start.
                if (Character.isLowSurrogate(committed.charAt(excess))) {
                    excess++;
                }
                committed.delete(0, excess);
            }
        }

        /**
         * Sends the Return held while the input method composed ({@link #sendKeyEvent})
         * now that the composition ended, after its text.
         */
        private void releaseReturn() {
            if (heldReturn.isEmpty()) {
                return;
            }
            committed.setLength(0);
            for (int[] key : heldReturn) {
                send(key[0], "", key[1], key[2]);
            }
            heldReturn.clear();
        }

        /**
         * Removes the characters (grapheme clusters) that the last {@code count} units
         * (UTF-16 units, or code points) of the committed tail touch and returns how
         * many native Backspaces delete them: one per character, plus one per unit
         * reaching past the tail, which no mirror can measure. The editable then
         * starts that much earlier.
         */
        private int takeCommitted(int count, boolean codePoints) {
            int end = committed.length();
            int start = end;
            int left = count;
            while (left > 0 && start > 0) {
                int codePoint = Character.codePointBefore(committed, start);
                start -= Character.charCount(codePoint);
                left -= codePoints ? 1 : Character.charCount(codePoint);
            }
            int characters = Math.max(0, left);
            int first = start;
            if (start != end) {
                BreakIterator clusters = BreakIterator.getCharacterInstance();
                clusters.setText(committed.toString());
                first = clusters.isBoundary(start) ? start : clusters.preceding(start);
                for (int at = first; at < end; at = clusters.following(at)) {
                    characters++;
                }
                committed.delete(first, end);
            }
            int units = end - first + Math.max(0, left);
            if (units != 0 && base != 0) {
                base = Math.max(0, base - units);
                updateSelection();
            }
            return characters;
        }

        /**
         * Whether input method offset {@code start} lies in text this connection knows:
         * the committed tail or the editable after it. Offsets before the tail name
         * native text no mirror has, PAD as the input method read it.
         */
        private boolean knows(int start) {
            return start >= base - committed.length();
        }

        /**
         * Takes committed text from input method offset {@code start} ({@link #knows})
         * to the editable back into it, deleting it natively with one Backspace per
         * character, so an input method can re-mark or replace a word it already
         * committed.
         */
        private void uncommit(int start) {
            int from = start - (base - committed.length());
            if (from >= committed.length()) {
                return;
            }
            String tail = committed.toString();
            BreakIterator clusters = BreakIterator.getCharacterInstance();
            clusters.setText(tail);
            if (!clusters.isBoundary(from)) {
                from = clusters.preceding(from);
            }
            int characters = 0;
            for (int at = from; at < tail.length(); at = clusters.following(at)) {
                characters++;
            }
            if (characters > MAX_UNCOMMIT) {
                // The native side replays only so many Backspaces at once.
                return;
            }
            String text = tail.substring(from);
            int selectionStart = Selection.getSelectionStart(composing);
            int selectionEnd = Selection.getSelectionEnd(composing);
            committed.setLength(from);
            base -= text.length();
            send(DELETE, "", characters, 0);
            composing.insert(0, text);
            Selection.setSelection(composing, selectionStart + text.length(),
                    selectionEnd + text.length());
        }

        /**
         * Starts the editable at input method offset {@code offset} after the native
         * cursor moved there over existing text: the committed tail keeps only what
         * still lies before it. Call with the editable empty.
         */
        void rebase(int offset) {
            int target = Math.max(0, offset);
            int keep = committed.length() - (base - target);
            if (target <= base && keep >= 0
                    && (keep == 0 || !Character.isHighSurrogate(committed.charAt(keep - 1)))) {
                committed.setLength(keep);
            } else {
                committed.setLength(0);
            }
            base = target;
            updateSelection();
        }

        @Override
        public boolean commitText(CharSequence text, int newCursorPosition) {
            if (!isActive()) {
                return false;
            }
            // Apply the replacement to the composing range/selection first: an
            // IME may commit part of a buffer with unmarked text on either side.
            // Full-editor mode does not synthesize printable key events.
            beginBatchEdit();
            super.commitText(text, newCursorPosition);
            commit(composing.toString());
            endBatchEdit();
            return true;
        }

        // Android 14's replacement API bypasses BaseInputConnection.commitText. Its
        // range may start in committed text: Gboard replaces a word it autocorrects.
        @Override
        public boolean replaceText(int start, int end, CharSequence text,
                int newCursorPosition, TextAttribute attributes) {
            if (!isActive()) {
                return false;
            }
            int low = Math.min(start, end);
            int high = Math.max(start, end);
            if (low >= 0 && !knows(low)) {
                // Replacing only the part it knows would leave the rest of the range.
                return false;
            }
            beginBatchEdit();
            if (low >= 0 && low < base) {
                uncommit(low);
            }
            boolean replaced = super.replaceText(local(low), local(high), text,
                    newCursorPosition, attributes);
            if (replaced) {
                commit(composing.toString());
            }
            endBatchEdit();
            return replaced;
        }

        @Override
        public boolean setComposingText(CharSequence text, int newCursorPosition) {
            if (!isActive()) {
                return false;
            }
            beginBatchEdit();
            super.setComposingText(text, newCursorPosition);
            reportPreedit();
            endBatchEdit();
            return true;
        }

        @Override
        public boolean finishComposingText() {
            if (!isActive()) {
                return false;
            }
            if (composing.length() != 0 || preeditReported) {
                commit(composing.toString());
            }
            return true;
        }

        /** The editable offset of input method offset {@code offset}, clamped into it. */
        private int local(int offset) {
            return Math.max(0, Math.min(offset - base, composing.length()));
        }

        /**
         * Up to {@code n} UTF-16 units before the cursor: the editable's, then the
         * committed tail's, then PAD for native text the connection doesn't know,
         * as far back as offset 0 (one PAD among sentences).
         */
        private String textBefore(int n) {
            int cursor = Math.min(Selection.getSelectionStart(composing),
                    Selection.getSelectionEnd(composing));
            int most = sentences ? Math.min(base, committed.length() + 1) : base;
            int count = Math.max(0, Math.min(n, most + cursor));
            int fromEditable = Math.min(count, cursor);
            int fromCommitted = Math.min(count - fromEditable, committed.length());
            StringBuilder text = new StringBuilder(count);
            for (int pad = count - fromEditable - fromCommitted; pad > 0; pad--) {
                text.append(PAD);
            }
            text.append(committed, committed.length() - fromCommitted, committed.length());
            text.append(composing, cursor - fromEditable, cursor);
            // Never start with the low half of a surrogate pair.
            if (text.length() != 0 && Character.isLowSurrogate(text.charAt(0))) {
                text.deleteCharAt(0);
            }
            return text.toString();
        }

        /**
         * Up to {@code n} UTF-16 units after the cursor: the editable's, then PAD for
         * native text the connection doesn't know (at most ORIGIN units, one among
         * sentences).
         */
        private String textAfter(int n) {
            int cursor = Math.max(Selection.getSelectionStart(composing),
                    Selection.getSelectionEnd(composing));
            int most = sentences ? composing.length() - cursor + 1 : ORIGIN;
            int count = Math.max(0, Math.min(n, most));
            int fromEditable = Math.min(count, composing.length() - cursor);
            StringBuilder text = new StringBuilder(count);
            text.append(composing, cursor, cursor + fromEditable);
            // Never end with the high half of a surrogate pair.
            if (fromEditable != 0 && Character.isHighSurrogate(text.charAt(fromEditable - 1))
                    && cursor + fromEditable < composing.length()) {
                text.setLength(fromEditable - 1);
                return text.toString();
            }
            for (int pad = count - fromEditable; pad > 0; pad--) {
                text.append(PAD);
            }
            return text.toString();
        }

        @Override
        public CharSequence getTextBeforeCursor(int length, int flags) {
            return isActive() ? textBefore(length) : null;
        }

        @Override
        public CharSequence getTextAfterCursor(int length, int flags) {
            return isActive() ? textAfter(length) : null;
        }

        @Override
        public SurroundingText getSurroundingText(int beforeLength, int afterLength, int flags) {
            if (!isActive()) {
                return null;
            }
            int a = Math.min(Selection.getSelectionStart(composing),
                    Selection.getSelectionEnd(composing));
            int b = Math.max(Selection.getSelectionStart(composing),
                    Selection.getSelectionEnd(composing));
            String before = textBefore(beforeLength);
            String text = before + composing.subSequence(a, b) + textAfter(afterLength);
            return new SurroundingText(text, before.length(), before.length() + b - a,
                    base + a - before.length());
        }

        // AnySoftKeyboard asks this for the cursor's offset when it takes up a word
        // again. Told nothing it took 0, marked no text and composed the whole word
        // after the letters already typed: "tto".
        @Override
        public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
            if (!isActive() || !sentences) {
                return null;
            }
            int a = Math.min(Selection.getSelectionStart(composing),
                    Selection.getSelectionEnd(composing));
            int b = Math.max(Selection.getSelectionStart(composing),
                    Selection.getSelectionEnd(composing));
            int all = COMMITTED_TAIL + composing.length() + 1;
            String before = textBefore(all);
            ExtractedText extracted = new ExtractedText();
            extracted.text = before + composing.subSequence(a, b) + textAfter(all);
            extracted.startOffset = base + a - before.length();
            extracted.partialStartOffset = -1;
            extracted.partialEndOffset = -1;
            extracted.selectionStart = before.length();
            extracted.selectionEnd = before.length() + b - a;
            return extracted;
        }

        @Override
        public TextSnapshot takeSnapshot() {
            // The base snapshot's text comes from getSurroundingText; only its
            // composing range is in editable offsets.
            TextSnapshot snapshot = super.takeSnapshot();
            if (snapshot == null || snapshot.getCompositionStart() < 0) {
                return snapshot;
            }
            return new TextSnapshot(snapshot.getSurroundingText(),
                    base + snapshot.getCompositionStart(), base + snapshot.getCompositionEnd(),
                    snapshot.getCursorCapsMode());
        }

        private int floorBoundary(int offset) {
            return floorUnit(composing, offset);
        }

        private int ceilBoundary(int offset) {
            return ceilUnit(composing, offset);
        }

        @Override
        public boolean setSelection(int start, int end) {
            if (!isActive()) {
                return false;
            }
            if (start < 0 || end < 0) {
                return true;
            }
            int length = composing.length();
            start -= base;
            end -= base;
            if (start < 0 || end < 0 || start > length || end > length) {
                // A cursor placed in native text (Gboard's space-bar swipe, its
                // editing arrows) moves there with arrow keys. A range there can't
                // be selected: Gboard's backspace swipe would delete text no one sees.
                if (start == end) {
                    moveCursor(base + start);
                }
                return true;
            }
            if (start == end) {
                start = end = floorBoundary(start);
            } else if (start < end) {
                start = floorBoundary(start);
                end = ceilBoundary(end);
            } else {
                start = ceilBoundary(start);
                end = floorBoundary(end);
            }
            super.setSelection(start, end);
            reportPreedit();
            return true;
        }

        /**
         * Moves the native cursor to input method offset {@code offset} outside the
         * editable with arrow keys, as a terminal needs: one press per character of
         * the committed tail crossed, one per unit of text the connection doesn't
         * know, or a single Home or End for a jump longer than MAX_CURSOR_KEYS.
         */
        private void moveCursor(int offset) {
            beginBatchEdit();
            // The input method's offsets stay valid: committing keeps the text in place.
            finishComposingText();
            int target = offset;
            int presses;
            int key;
            if (target < base) {
                key = KeyEvent.KEYCODE_DPAD_LEFT;
                int known = base - committed.length();
                presses = Math.max(0, known - target);
                int from = Math.max(target, known) - known;
                if (from < committed.length()) {
                    String tail = committed.toString();
                    BreakIterator clusters = BreakIterator.getCharacterInstance();
                    clusters.setText(tail);
                    if (!clusters.isBoundary(from)) {
                        from = clusters.preceding(from);
                        target = known + from;
                    }
                    for (int at = from; at < tail.length(); at = clusters.following(at)) {
                        presses++;
                    }
                }
            } else {
                key = KeyEvent.KEYCODE_DPAD_RIGHT;
                presses = target - base;
            }
            if (presses > MAX_CURSOR_KEYS) {
                key = key == KeyEvent.KEYCODE_DPAD_LEFT
                        ? KeyEvent.KEYCODE_MOVE_HOME : KeyEvent.KEYCODE_MOVE_END;
                presses = 1;
            }
            for (int press = 0; press < presses; press++) {
                send(KEY_DOWN, "", key, 0);
                send(KEY_UP, "", key, 0);
            }
            rebase(target);
            endBatchEdit();
        }

        @Override
        public boolean setComposingRegion(int start, int end) {
            if (!isActive()) {
                return false;
            }
            int low = Math.min(start, end);
            int high = Math.max(start, end);
            if (low >= 0 && low < high && !knows(low)) {
                // SwiftKey reads the made-up text before the cursor and, after a
                // period, re-marks the word before it at offsets of its own, far before
                // the committed tail. Marking from the tail's start instead would take
                // back (Backspace natively) everything typed since the line began, and
                // the next composition would replace all of it. Nothing is marked.
                updateSelection();
                return true;
            }
            beginBatchEdit();
            if (low >= 0 && low < Math.min(high, base)) {
                // Marking committed text, as Gboard does to autocorrect a word,
                // takes it back so what replaces it replaces it natively too.
                uncommit(low);
            }
            super.setComposingRegion(floorBoundary(local(low)), ceilBoundary(local(high)));
            reportPreedit();
            endBatchEdit();
            return true;
        }

        @Override
        public boolean deleteSurroundingText(int beforeLength, int afterLength) {
            return deleteSurrounding(beforeLength, afterLength, false);
        }

        @Override
        public boolean deleteSurroundingTextInCodePoints(int beforeLength, int afterLength) {
            return deleteSurrounding(beforeLength, afterLength, true);
        }

        private boolean deleteSurrounding(int beforeLength, int afterLength, boolean codePoints) {
            if (!isActive()) {
                return false;
            }
            int before = Math.max(0, beforeLength);
            int after = Math.max(0, afterLength);
            int a = Math.min(Selection.getSelectionStart(composing),
                    Selection.getSelectionEnd(composing));
            int b = Math.max(Selection.getSelectionStart(composing),
                    Selection.getSelectionEnd(composing));
            int ca = getComposingSpanStart(composing);
            int cb = getComposingSpanEnd(composing);
            if (ca >= 0 && cb >= 0) {
                // BaseInputConnection protects both the selection and composing span.
                a = Math.min(a, Math.min(ca, cb));
                b = Math.max(b, Math.max(ca, cb));
            }
            int length = composing.length();
            int availableBefore = codePoints ? Character.codePointCount(composing, 0, a) : a;
            int availableAfter = codePoints
                    ? Character.codePointCount(composing, b, length) : length - b;
            beginBatchEdit();
            if (codePoints) {
                super.deleteSurroundingTextInCodePoints(before, after);
            } else {
                // Widen a UTF-16 deletion by one unit rather than leave half a surrogate.
                int from = floorBoundary(a - Math.min(before, a));
                int to = ceilBoundary(b + Math.min(after, length - b));
                super.deleteSurroundingText(a - from, to - b);
            }
            if (composing.length() != length) {
                reportPreedit();
            }
            int beyond = Math.max(0, before - availableBefore);
            if (sentences && committed.length() != 0) {
                beyond = Math.min(beyond, codePoints
                        ? Character.codePointCount(committed, 0, committed.length())
                        : committed.length());
            }
            int outsideBefore = takeCommitted(beyond, codePoints);
            int outsideAfter = Math.max(0, after - availableAfter);
            if (outsideBefore != 0 || outsideAfter != 0) {
                // The native document is not mirrored: these are counts of native
                // Backspace and Delete presses, not offsets into the field.
                send(DELETE, "", outsideBefore, outsideAfter);
            }
            endBatchEdit();
            return true;
        }

        @Override
        public boolean sendKeyEvent(KeyEvent event) {
            if (!isActive()) {
                return false;
            }
            int kind = keyKind(event);
            if (kind < 0) {
                return false;
            }
            int keyCode = event.getKeyCode();
            if ((keyCode == KeyEvent.KEYCODE_ENTER || keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER)
                    && (!heldReturn.isEmpty() || composing.length() != 0 || preeditReported)) {
                // Samsung Keyboard sends Return while it composes and ends the
                // composition after: sent now, it would reach the program ahead of the
                // word, which the terminal keeps for the input method meanwhile. The
                // word goes first, as a text field shows it.
                heldReturn.add(new int[] {kind, keyCode, event.getMetaState()});
                return true;
            }
            String typed = keyText(event);
            if (kind == KEY_DOWN || kind == KEY_REPEAT) {
                if (keyCode == KeyEvent.KEYCODE_DEL) {
                    // The input method drops the character it deleted from its own copy.
                    takeCommitted(1, true);
                } else if (!typed.isEmpty() && composing.length() == 0 && !event.isCtrlPressed()
                        && !event.isAltPressed() && !event.isMetaPressed()) {
                    // Samsung Keyboard types Space and symbols in Korean as keys, then
                    // re-marks the text from the syllable before them to compose over it.
                    remember(typed);
                    updateSelection();
                } else {
                    // Other keys change the field in ways no mirror follows.
                    committed.setLength(0);
                }
            }
            // Keep IME keys in the same FIFO as commits: dispatching to the NDK
            // input queue would let Enter overtake a preceding clipboard commit.
            // Hardware events still go through NativeActivity's untouched queue.
            send(kind, typed, keyCode, event.getMetaState());
            return true;
        }

        @Override
        public boolean performContextMenuAction(int id) {
            if (!isActive()) {
                return false;
            }
            int command = contextCommand(id);
            if (command < 0) {
                return false;
            }
            finishComposingText();
            committed.setLength(0);
            send(COMMAND, "", command, 0);
            return true;
        }
    }

    /**
     * The focused field native code reports, as the input method edits it: its text
     * with the input method's selection and composition, and what native code has
     * of it. Native code's text lacks the composition: it keeps the range the
     * composition replaces ({@link #replaced}) selected until the commit, so its text
     * is the editable with that range in place of the composition. Edits go to
     * native code as the range they replace (SELECT), then the text (COMMIT) or
     * composition (PREEDIT) that replaces it.
     */
    private final class FieldMirror {
        final long session;
        final boolean autocorrect;
        boolean live;
        final Editable text;
        // The native text the composition stands for while native code composes;
        // null for committed text, including a command the IME is still composing.
        String replaced;
        // Android can create a successor before closing the connection that set the span.
        FieldConnection composing;
        // The native selection the edits sent leave (UTF-16, into native text).
        int nativeAnchor;
        int nativeFocus;

        FieldMirror(long session, String value, int anchor, int focus, boolean autocorrect,
                boolean live) {
            this.live = live;
            this.session = session;
            this.autocorrect = autocorrect;
            text = Editable.Factory.getInstance().newEditable(value);
            nativeAnchor = Math.max(0, Math.min(anchor, value.length()));
            nativeFocus = Math.max(0, Math.min(focus, value.length()));
            Selection.setSelection(text, nativeAnchor, nativeFocus);
        }

        /** Native code's text: the editable with the composition's range in its place. */
        String nativeText() {
            int start = BaseInputConnection.getComposingSpanStart(text);
            int end = BaseInputConnection.getComposingSpanEnd(text);
            if (replaced == null || start < 0 || end < start) {
                return text.toString();
            }
            return new StringBuilder(text.length() - (end - start) + replaced.length())
                    .append(text, 0, start).append(replaced).append(text, end, text.length())
                    .toString();
        }

        /** Native code selects {@code anchor..focus}, what the next edit replaces. */
        void select(int anchor, int focus) {
            send(session, SELECT, "", anchor, focus);
            nativeAnchor = anchor;
            nativeFocus = focus;
        }

        /** Native code replaces its selection (and composition) with {@code committed}. */
        void commit(String committed) {
            send(session, COMMIT, committed, 0, 0);
            nativeAnchor = Math.min(nativeAnchor, nativeFocus) + committed.length();
            nativeFocus = nativeAnchor;
            replaced = null;
        }

        // A single IME revision can cross the token boundary before the owner reports it.
        boolean liveToken(int start, int end) {
            if (!live) {
                return false;
            }
            for (int i = start; i < end; i++) {
                char c = text.charAt(i);
                if (Character.isWhitespace(c) || Character.isSpaceChar(c) || c == '\u0085') {
                    return false;
                }
            }
            return true;
        }

        /** Native code composes the editable's composition, its selection inside it. */
        void preedit() {
            int start = BaseInputConnection.getComposingSpanStart(text);
            int end = BaseInputConnection.getComposingSpanEnd(text);
            int length = end - start;
            int a = Math.max(0, Math.min(Selection.getSelectionStart(text) - start, length));
            int b = Math.max(0, Math.min(Selection.getSelectionEnd(text) - start, length));
            send(session, PREEDIT, text.subSequence(start, end).toString(), a, b);
        }

        /**
         * Native code commits its composition as the editable shows it: its text is
         * the editable again, which may keep composing.
         */
        void flatten() {
            if (replaced == null) {
                return;
            }
            int start = BaseInputConnection.getComposingSpanStart(text);
            int end = BaseInputConnection.getComposingSpanEnd(text);
            if (start < 0 || end < start) {
                cancelComposition();
                return;
            }
            select(start, start + replaced.length());
            commit(text.subSequence(start, end).toString());
        }

        /**
         * After {@link #flatten}: native code composes the editable's composition
         * again, over its own copy of that text, or takes its selection.
         */
        void recompose() {
            int start = BaseInputConnection.getComposingSpanStart(text);
            int end = BaseInputConnection.getComposingSpanEnd(text);
            if (start < 0 || start >= end) {
                BaseInputConnection.removeComposingSpans(text);
                syncSelection();
                return;
            }
            if (liveToken(start, end)) {
                syncSelection();
                return;
            }
            replaced = text.subSequence(start, end).toString();
            select(start, end);
            preedit();
        }

        /** Native code takes the editable's selection, outside a composition. */
        void syncSelection() {
            if (replaced != null) {
                return;
            }
            int anchor = Selection.getSelectionStart(text);
            int focus = Selection.getSelectionEnd(text);
            if (anchor >= 0 && focus >= 0 && (anchor != nativeAnchor || focus != nativeFocus)) {
                live = false;
                select(anchor, focus);
            }
        }

        /** Ends the composition in native code and here, its range back in its place. */
        void cancelComposition() {
            composing = null;
            if (replaced == null) {
                // A live command is already committed, but its IME span belongs to this connection.
                BaseInputConnection.removeComposingSpans(text);
                return;
            }
            send(session, PREEDIT, "", 0, 0);
            int start = BaseInputConnection.getComposingSpanStart(text);
            int end = BaseInputConnection.getComposingSpanEnd(text);
            if (start >= 0 && end >= start) {
                text.replace(start, end, replaced);
            }
            replaced = null;
            BaseInputConnection.removeComposingSpans(text);
            int length = text.length();
            Selection.setSelection(text, Math.min(nativeAnchor, length),
                    Math.min(nativeFocus, length));
        }
    }

    /** The grapheme cluster boundary before {@code offset} in {@code text}. */
    private static int precedingCluster(CharSequence text, int offset) {
        if (offset <= 0) {
            return 0;
        }
        BreakIterator clusters = BreakIterator.getCharacterInstance();
        clusters.setText(text.toString());
        int at = clusters.preceding(Math.min(offset, text.length()));
        return at == BreakIterator.DONE ? 0 : at;
    }

    /** The grapheme cluster boundary after {@code offset} in {@code text}. */
    private static int followingCluster(CharSequence text, int offset) {
        if (offset >= text.length()) {
            return text.length();
        }
        BreakIterator clusters = BreakIterator.getCharacterInstance();
        clusters.setText(text.toString());
        int at = clusters.following(Math.max(offset, 0));
        return at == BreakIterator.DONE ? text.length() : at;
    }

    /** {@code count} code points before {@code offset} in {@code text}, or its start. */
    private static int codePointsBack(CharSequence text, int offset, int count) {
        int at = offset;
        for (int n = 0; n < count && at > 0; n++) {
            at -= Character.charCount(Character.codePointBefore(text, at));
        }
        return at;
    }

    /** {@code count} code points after {@code offset} in {@code text}, or its end. */
    private static int codePointsAhead(CharSequence text, int offset, int count) {
        int at = offset;
        for (int n = 0; n < count && at < text.length(); n++) {
            at += Character.charCount(Character.codePointAt(text, at));
        }
        return at;
    }

    /**
     * The input connection of a field native code reports: the input method edits
     * the field's mirror ({@link FieldMirror}) at once, as in a text view, and every
     * edit goes to native code as the range it replaces and its replacement.
     */
    private final class FieldConnection extends Connection {
        private final FieldMirror field;

        FieldConnection(EditorView view, FieldMirror field) {
            super(view, field.session);
            this.field = field;
        }

        @Override
        boolean isCurrent() {
            return super.isCurrent() && field == StencilActivity.this.field;
        }

        @Override
        public Editable getEditable() {
            return isActive() ? field.text : null;
        }

        @Override
        void cancel() {
            if (isCurrent() && field.composing == this) {
                field.cancelComposition();
            }
            super.cancel();
        }

        @Override
        void reportSelection() {
            Editable text = field.text;
            inputMethodManager().updateSelection(view, Selection.getSelectionStart(text),
                    Selection.getSelectionEnd(text), getComposingSpanStart(text),
                    getComposingSpanEnd(text));
        }

        /**
         * The native range the next text replaces: the composition's, else the
         * selection.
         */
        private int[] target() {
            Editable text = field.text;
            int start = getComposingSpanStart(text);
            if (start >= 0) {
                return new int[] {start, field.replaced == null ? getComposingSpanEnd(text)
                        : start + field.replaced.length()};
            }
            int anchor = Math.max(0, Selection.getSelectionStart(text));
            int focus = Math.max(0, Selection.getSelectionEnd(text));
            return new int[] {Math.min(anchor, focus), Math.max(anchor, focus)};
        }

        @Override
        public boolean commitText(CharSequence text, int newCursorPosition) {
            if (!isActive()) {
                return false;
            }
            beginBatchEdit();
            int[] range = target();
            // The next word can start in this batch, before the owner reports its policy.
            field.live = false;
            field.select(range[0], range[1]);
            field.commit(text.toString());
            super.commitText(text, newCursorPosition);
            // A cursor placed elsewhere than after the text moves there.
            field.syncSelection();
            updateSelection();
            endBatchEdit();
            return true;
        }

        @Override
        public boolean setComposingText(CharSequence text, int newCursorPosition) {
            if (!isActive()) {
                return false;
            }
            beginBatchEdit();
            int[] range = target();
            String replaced = field.replaced != null ? field.replaced
                    : field.text.subSequence(range[0], range[1]).toString();
            super.setComposingText(text, newCursorPosition);
            field.composing = this;
            int start = getComposingSpanStart(field.text);
            int end = getComposingSpanEnd(field.text);
            if (start >= 0 && start < end) {
                if (field.liveToken(start, end)) {
                    String revision = field.text.subSequence(start, end).toString();
                    // Send only new letters on ordinary typing, not a selection and
                    // a replacement of the whole word on every round trip.
                    if (field.replaced == null && revision.startsWith(replaced)
                            && field.nativeAnchor == range[1] && field.nativeFocus == range[1]) {
                        if (revision.length() > replaced.length()) {
                            field.commit(revision.substring(replaced.length()));
                        }
                    } else {
                        field.select(range[0], range[1]);
                        field.commit(revision);
                    }
                    field.syncSelection();
                } else {
                    field.select(range[0], range[1]);
                    field.replaced = replaced;
                    field.preedit();
                }
            } else {
                // An empty composition deletes what it replaces.
                removeComposingSpans(field.text);
                if (field.replaced != null || range[0] != range[1]) {
                    field.live = false;
                    field.select(range[0], range[1]);
                    field.commit("");
                }
                field.syncSelection();
            }
            updateSelection();
            endBatchEdit();
            return true;
        }

        @Override
        public boolean setComposingRegion(int start, int end) {
            if (!isActive()) {
                return false;
            }
            Editable text = field.text;
            int length = text.length();
            int low = Math.max(0, Math.min(Math.min(start, end), length));
            int high = Math.max(0, Math.min(Math.max(start, end), length));
            beginBatchEdit();
            field.flatten();
            super.setComposingRegion(floorUnit(text, low), ceilUnit(text, high));
            field.composing = this;
            field.recompose();
            updateSelection();
            endBatchEdit();
            return true;
        }

        @Override
        public boolean finishComposingText() {
            if (!isActive()) {
                return false;
            }
            beginBatchEdit();
            field.flatten();
            super.finishComposingText();
            field.syncSelection();
            updateSelection();
            endBatchEdit();
            return true;
        }

        @Override
        public boolean deleteSurroundingText(int beforeLength, int afterLength) {
            return deleteSurrounding(beforeLength, afterLength, false);
        }

        @Override
        public boolean deleteSurroundingTextInCodePoints(int beforeLength, int afterLength) {
            return deleteSurrounding(beforeLength, afterLength, true);
        }

        private boolean deleteSurrounding(int beforeLength, int afterLength, boolean codePoints) {
            if (!isActive()) {
                return false;
            }
            Editable text = field.text;
            int before = Math.max(0, beforeLength);
            int after = Math.max(0, afterLength);
            int anchor = Math.max(0, Selection.getSelectionStart(text));
            int focus = Math.max(0, Selection.getSelectionEnd(text));
            int a = Math.min(anchor, focus);
            int b = Math.max(anchor, focus);
            int ca = getComposingSpanStart(text);
            int cb = getComposingSpanEnd(text);
            if (ca >= 0 && cb >= 0) {
                // BaseInputConnection protects both the selection and composing span.
                a = Math.min(a, Math.min(ca, cb));
                b = Math.max(b, Math.max(ca, cb));
            }
            int length = text.length();
            int from;
            int to;
            if (codePoints) {
                from = codePointsBack(text, a, before);
                to = codePointsAhead(text, b, after);
            } else {
                // Widen a UTF-16 deletion by one unit rather than leave half a surrogate.
                from = floorUnit(text, a - Math.min(before, a));
                to = ceilUnit(text, b + Math.min(after, length - b));
            }
            beginBatchEdit();
            field.flatten();
            if (to > b || from < a) {
                field.live = false;
            }
            // After first: the range before keeps its offsets.
            if (to > b) {
                field.select(b, to);
                field.commit("");
            }
            if (from < a) {
                field.select(from, a);
                field.commit("");
            }
            super.deleteSurroundingText(a - from, to - b);
            field.recompose();
            updateSelection();
            endBatchEdit();
            return true;
        }

        @Override
        public boolean setSelection(int start, int end) {
            if (!isActive()) {
                return false;
            }
            Editable text = field.text;
            int length = text.length();
            if (start < 0 || end < 0 || start > length || end > length) {
                return true;
            }
            if (start == end) {
                start = end = floorUnit(text, start);
            } else if (start < end) {
                start = floorUnit(text, start);
                end = ceilUnit(text, end);
            } else {
                start = ceilUnit(text, start);
                end = floorUnit(text, end);
            }
            beginBatchEdit();
            int ca = getComposingSpanStart(text);
            int cb = getComposingSpanEnd(text);
            boolean inside = ca >= 0 && Math.min(start, end) >= ca && Math.max(start, end) <= cb;
            if (ca >= 0 && !inside) {
                // Native code selects nothing outside its composition: it ends.
                field.flatten();
                removeComposingSpans(text);
            }
            super.setSelection(start, end);
            if (inside && field.replaced != null) {
                field.preedit();
            } else {
                field.syncSelection();
            }
            updateSelection();
            endBatchEdit();
            return true;
        }

        // Android 14's replacement API; BaseInputConnection's bypasses commitText.
        @Override
        public boolean replaceText(int start, int end, CharSequence text,
                int newCursorPosition, TextAttribute attributes) {
            if (!isActive()) {
                return false;
            }
            Editable content = field.text;
            int length = content.length();
            int low = floorUnit(content, Math.max(0, Math.min(Math.min(start, end), length)));
            int high = ceilUnit(content, Math.max(0, Math.min(Math.max(start, end), length)));
            beginBatchEdit();
            field.flatten();
            removeComposingSpans(content);
            field.live = false;
            field.select(low, high);
            field.commit(text.toString());
            content.replace(low, high, text);
            int cursor = newCursorPosition > 0 ? low + text.length() + newCursorPosition - 1
                    : low + newCursorPosition;
            Selection.setSelection(content, Math.max(0, Math.min(cursor, content.length())));
            field.syncSelection();
            updateSelection();
            endBatchEdit();
            return true;
        }

        /**
         * The input method's notice that it autocorrected a word. It commits the
         * correction itself, after the notice (Gboard under a hardware keyboard) or
         * before it (AOSP's keyboard, whose corrected word then sits where the notice
         * points): a text view only flashes that text, and the field stays as it is.
         */
        @Override
        public boolean commitCorrection(CorrectionInfo correction) {
            return isActive();
        }

        @Override
        public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
            if (!isActive()) {
                return null;
            }
            Editable text = field.text;
            ExtractedText extracted = new ExtractedText();
            extracted.text = request != null
                    && (request.flags & InputConnection.GET_TEXT_WITH_STYLES) != 0
                    ? new android.text.SpannableString(text) : text.toString();
            extracted.startOffset = 0;
            extracted.partialStartOffset = -1;
            extracted.partialEndOffset = -1;
            extracted.selectionStart = Selection.getSelectionStart(text);
            extracted.selectionEnd = Selection.getSelectionEnd(text);
            return extracted;
        }

        @Override
        public boolean sendKeyEvent(KeyEvent event) {
            if (!isActive()) {
                return false;
            }
            int kind = keyKind(event);
            if (kind < 0) {
                return false;
            }
            String typed = keyText(event);
            beginBatchEdit();
            if (kind != KEY_UP) {
                if (getComposingSpanStart(field.text) >= 0) {
                    // Keys act on native code's text, not inside a composition.
                    field.flatten();
                    removeComposingSpans(field.text);
                }
                predict(event, typed);
            }
            // In the FIFO with the edits before it, as in EditorConnection.
            send(kind, typed, event.getKeyCode(), event.getMetaState());
            updateSelection();
            endBatchEdit();
            return true;
        }

        /**
         * Applies key press {@code event} to the mirror as native code does where it
         * can tell: Backspace and Delete delete the selection or the character beside
         * it, a character replaces the selection. Other keys' changes arrive with
         * native code's next report.
         */
        private void predict(KeyEvent event, String typed) {
            if (event.isCtrlPressed() || event.isAltPressed() || event.isMetaPressed()) {
                return;
            }
            Editable text = field.text;
            int anchor = Math.max(0, Selection.getSelectionStart(text));
            int focus = Math.max(0, Selection.getSelectionEnd(text));
            int a = Math.min(anchor, focus);
            int b = Math.max(anchor, focus);
            String inserted = "";
            if (event.getKeyCode() == KeyEvent.KEYCODE_DEL) {
                a = a == b ? precedingCluster(text, a) : a;
            } else if (event.getKeyCode() == KeyEvent.KEYCODE_FORWARD_DEL) {
                b = a == b ? followingCluster(text, b) : b;
            } else if (!typed.isEmpty()) {
                inserted = typed;
            } else {
                return;
            }
            field.live = false;
            text.replace(a, b, inserted);
            int caret = a + inserted.length();
            Selection.setSelection(text, caret);
            field.nativeAnchor = caret;
            field.nativeFocus = caret;
        }

        @Override
        public boolean performContextMenuAction(int id) {
            if (!isActive()) {
                return false;
            }
            int command = contextCommand(id);
            if (command < 0) {
                return false;
            }
            finishComposingText();
            send(COMMAND, "", command, 0);
            return true;
        }
    }
}
