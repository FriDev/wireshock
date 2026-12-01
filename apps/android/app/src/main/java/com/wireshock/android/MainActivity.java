package com.wireshock.android;

import android.Manifest;
import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.content.pm.ShortcutInfo;
import android.content.pm.ShortcutManager;
import android.content.SharedPreferences;
import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.Icon;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.util.Log;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.inputmethod.EditorInfo;
import android.webkit.CookieManager;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import androidx.webkit.WebSettingsCompat;
import androidx.webkit.WebViewCompat;
import androidx.webkit.WebViewFeature;

import org.json.JSONException;
import org.json.JSONObject;

import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

public final class MainActivity extends Activity {
    private static final String OPEN_CONNECTION = "com.wireshock.android.CONNECTION";
    private static final String USER_AGENT_SUFFIX = " WireShockAndroid/1";
    private static final String READ_WEB_THEME = "() => {"
        + "const root = document.documentElement;"
        + "const scheme = root.dataset.theme || (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');"
        + "const meta = document.querySelector('meta[name=theme-color]:not([media])')"
        + " || document.querySelector('meta[name=theme-color][media*=\"' + scheme + '\"]');"
        + "const color = meta?.content || getComputedStyle(root).getPropertyValue('--bg').trim();"
        + "return 'theme:' + scheme + ':' + color;"
        + "}";
    private final Handler handler = new Handler(Looper.getMainLooper());
    private final ExecutorService verifier = Executors.newSingleThreadExecutor();
    private final Runnable check = new Runnable() {
        @Override public void run() {
            WireShock.schedule(MainActivity.this);
            handler.postDelayed(this, 60_000);
        }
    };
    private String origin;
    private WebView web;
    private FrameLayout root;
    private FrameLayout chrome;
    private ValueCallback<Uri[]> chosenFiles;
    private final SharedPreferences.OnSharedPreferenceChangeListener onStateChange = (prefs, key) -> {
        if ("snapshot".equals(key) || "push_registered".equals(key) || "owner".equals(key)) updateStats();
    };
    private TextView stats;
    private LinearLayout errorPanel;
    private ProgressBar progress;
    private boolean systemDark;
    private Boolean webDark;
    private int webThemeColor;
    private boolean dark;
    private int ink;
    private int muted;
    private int surface;
    private int accent;
    private int canvas;
    private int screen;
    private boolean notificationsEnabled;
    private int navigationInset;
    private boolean finishingSignIn;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        systemDark = (getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK)
            == Configuration.UI_MODE_NIGHT_YES;
        setPanelPalette(systemDark);
        if (Build.VERSION.SDK_INT >= 30) getWindow().setDecorFitsSystemWindows(false);
        if (Build.VERSION.SDK_INT >= 29) getWindow().setNavigationBarContrastEnforced(false);
        getWindow().setNavigationBarColor(Color.TRANSPARENT);
        origin = WireShock.connection(this);
        root = new FrameLayout(this);
        setSystemBars(canvas, dark);
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            if (Build.VERSION.SDK_INT >= 30) {
                android.graphics.Insets bars = insets.getInsets(WindowInsets.Type.systemBars()
                    | WindowInsets.Type.displayCutout());
                int keyboard = insets.getInsets(WindowInsets.Type.ime()).bottom;
                view.setPadding(bars.left, bars.top, bars.right, keyboard);
                updateNavigationInset(keyboard == 0 ? bars.bottom : 0);
                return WindowInsets.CONSUMED;
            }
            int bottom = insets.getSystemWindowInsetBottom();
            int stable = insets.getStableInsetBottom();
            view.setPadding(insets.getSystemWindowInsetLeft(), insets.getSystemWindowInsetTop(),
                insets.getSystemWindowInsetRight(), bottom > stable ? bottom : 0);
            updateNavigationInset(bottom > stable ? 0 : bottom);
            return insets.consumeSystemWindowInsets();
        });
        setContentView(root);
        WireShock.state(this).registerOnSharedPreferenceChangeListener(onStateChange);
        MailNotifications.createChannel(this);
        notificationsEnabled = MailNotifications.enabled(this);
        if (origin.isEmpty()) showConnection(false); else showMail(messagePath(getIntent()));
        handleIntent(getIntent());
        addConnectionShortcut();
    }

    @Override
    protected void onResume() {
        super.onResume();
        boolean enabled = MailNotifications.enabled(this);
        if (enabled != notificationsEnabled) {
            notificationsEnabled = enabled;
            AndroidPush.refresh(this);
        }
        if (!origin.isEmpty()) handler.post(check);
        if (web != null) {
            web.onResume();
            web.evaluateJavascript("navigator.serviceWorker?.getRegistration().then(r => r?.update()).catch(() => {});"
                + "window.dispatchEvent(new Event('wireshock-android-resume'));", null);
        }
        updateStats();
    }

    @Override
    protected void onPause() {
        handler.removeCallbacks(check);
        if (web != null) web.onPause();
        CookieManager.getInstance().flush();
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        WireShock.state(this).unregisterOnSharedPreferenceChangeListener(onStateChange);
        verifier.shutdownNow();
        if (web != null) {
            ((ViewGroup) web.getParent()).removeView(web);
            web.destroy();
        }
        super.onDestroy();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        if (!handleIntent(intent)) {
            String path = messagePath(intent);
            if (!"/".equals(path)) showMail(path);
        }
    }

    private boolean handleIntent(Intent intent) {
        if (OPEN_CONNECTION.equals(intent.getAction())) {
            if (origin.isEmpty()) showConnection(false); else showSettings();
            return true;
        }
        Uri uri = intent.getData();
        if (!Intent.ACTION_VIEW.equals(intent.getAction()) || !AndroidSignIn.isCallback(uri)) return false;
        String codeVerifier = AndroidSignIn.takeVerifier(this, origin, uri);
        if (codeVerifier == null || finishingSignIn) return true;
        String code = uri.getQueryParameter("code");
        if (code == null || !code.matches("[A-Za-z0-9_-]{43}")) {
            String error = uri.getQueryParameter("error");
            String message;
            if ("invite_required".equals(error) || "invalid_invite".equals(error)) {
                message = "An active invite is required to create an account.";
            } else if ("signups_closed".equals(error)) {
                message = "This server’s administrator manages new accounts.";
            } else if ("google_cancelled".equals(error)) {
                message = "Google sign-in was canceled.";
            } else {
                message = "Sign-in couldn’t finish. Try again.";
            }
            Toast.makeText(this, message, Toast.LENGTH_LONG).show();
            return true;
        }

        finishingSignIn = true;
        String selected = origin;
        verifier.execute(() -> {
            boolean signedIn;
            try {
                JSONObject result = new WireApi(selected).exchangeSignIn(code, codeVerifier);
                signedIn = result.optJSONObject("user") != null;
            } catch (java.io.IOException | JSONException error) {
                signedIn = false;
            }
            boolean success = signedIn;
            runOnUiThread(() -> {
                finishingSignIn = false;
                if (isDestroyed() || !origin.equals(selected)) return;
                if (success) {
                    showMail("/");
                    WireShock.checkNow(this, "mail-session");
                } else {
                    Toast.makeText(this, "Sign-in couldn’t finish. Try again.", Toast.LENGTH_LONG).show();
                }
            });
        });
        return true;
    }

    private void addConnectionShortcut() {
        ShortcutManager manager = getSystemService(ShortcutManager.class);
        if (manager == null) return;
        try {
            manager.addDynamicShortcuts(java.util.Collections.singletonList(
                new ShortcutInfo.Builder(this, "connection")
                    .setShortLabel("Connection")
                    .setLongLabel("Connection and notifications")
                    .setIcon(Icon.createWithResource(this, R.drawable.prism))
                    .setIntent(new Intent(OPEN_CONNECTION, null, this, MainActivity.class))
                    .build()));
        } catch (IllegalArgumentException | IllegalStateException | SecurityException error) {
            Log.w("WireShock", "Could not register the Connection shortcut", error);
        }
    }

    private String messagePath(Intent intent) {
        String id = intent.getStringExtra("message");
        String owner = WireShock.state(this).getString("owner", "");
        if (id == null || !id.matches("[1-9][0-9]{0,18}") || owner.isEmpty()
            || !owner.equals(intent.getStringExtra("owner")) || !origin.equals(intent.getStringExtra("origin"))) return "/";
        return "/#/message/" + id;
    }

    private void showConnection(boolean change) {
        int currentScreen = ++screen;
        stats = null;
        LinearLayout content = panel();
        ImageView logo = new ImageView(this);
        logo.setImageResource(R.drawable.prism);
        content.addView(logo, new LinearLayout.LayoutParams(dp(60), dp(60)));
        TextView title = text(change ? "Connect to a server" : "Welcome to WireShock", 32, ink);
        title.setTypeface(Typeface.DEFAULT, Typeface.BOLD);
        if (Build.VERSION.SDK_INT >= 28) title.setAccessibilityHeading(true);
        add(content, title, 24);
        add(content, text("Use your WireShock account or connect to your own server.", 16, muted), 10);

        Button hosted = button("Continue to WireShock", true);
        hosted.setOnClickListener(view -> connect(WireShock.HOSTED));
        add(content, hosted, 28);
        add(content, text("Self-hosted server", 16, ink), 30);
        EditText address = new EditText(this);
        address.setTextColor(ink);
        address.setHintTextColor(muted);
        address.setHint("https://mail.example.org");
        address.setContentDescription("Self-hosted server URL");
        address.setSingleLine();
        address.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        address.setImeOptions(EditorInfo.IME_ACTION_GO);
        address.setMinHeight(dp(48));
        if (change && !WireShock.HOSTED.equals(origin)) address.setText(origin);
        add(content, address, 6);
        TextView message = text("", 14, muted);
        message.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        Button custom = button("Connect to server", false);
        address.setOnEditorActionListener((view, action, event) -> {
            if (action != EditorInfo.IME_ACTION_GO) return false;
            if (custom.isEnabled()) custom.performClick();
            return true;
        });
        custom.setOnClickListener(view -> {
            String raw = address.getText().toString().trim();
            String candidate = WireShock.origin(raw);
            if (candidate.isEmpty() || !raw.matches("(?i)https://[^/?#]+/?")) {
                address.requestFocus();
                address.setError("Enter the HTTPS address of your WireShock server.");
                return;
            }
            address.setError(null);
            ((android.view.inputmethod.InputMethodManager) getSystemService(INPUT_METHOD_SERVICE))
                .hideSoftInputFromWindow(address.getWindowToken(), 0);
            address.setEnabled(false);
            hosted.setEnabled(false);
            custom.setEnabled(false);
            message.setText("Checking server…");
            verifier.execute(() -> {
                boolean valid;
                try {
                    JSONObject info = new WireApi(candidate).get("/api/info", null);
                    valid = "WireShock".equals(info.optString("name"))
                        && candidate.equals(WireShock.origin(info.optString("public_url")));
                } catch (Exception error) {
                    valid = false;
                }
                boolean reachable = valid;
                runOnUiThread(() -> {
                    if (isDestroyed() || screen != currentScreen) return;
                    address.setEnabled(true);
                    hosted.setEnabled(true);
                    custom.setEnabled(true);
                    if (reachable) connect(candidate);
                    else message.setText("Couldn’t reach WireShock at this address. Check the URL and try again.");
                });
            });
        });
        add(content, custom, 12);
        add(content, message, 8);
        if (change) {
            Button back = button("Back to settings", false);
            back.setOnClickListener(view -> showSettings());
            add(content, back, 10);
        }
    }

    private void connect(String selected) {
        ((android.view.inputmethod.InputMethodManager) getSystemService(INPUT_METHOD_SERVICE))
            .hideSoftInputFromWindow(root.getWindowToken(), 0);
        synchronized (WireShock.STATE_LOCK) {
            if (!selected.equals(origin)) {
                AndroidSignIn.clear(this);
                String previous = origin;
                String owner = WireShock.state(this).getString("owner", "");
                String installation = WireShock.state(this).getString("installation", "");
                if (!previous.isEmpty() && !owner.isEmpty() && !installation.isEmpty()) {
                    verifier.execute(() -> AndroidPush.unregister(this, new WireApi(previous), owner, installation));
                }
                origin = selected;
                webDark = null;
                setPanelPalette(systemDark);
                WireShock.state(this).edit().putString("connection", selected).remove("installation").apply();
                WireShock.clearInbox(this);
                if (web != null) {
                    ((ViewGroup) web.getParent()).removeView(web);
                    web.destroy();
                    web = null;
                    chrome = null;
                }
            }
        }
        showMail("/");
        WireShock.schedule(this);
        handler.removeCallbacks(check);
        handler.postDelayed(check, 60_000);
        if (Build.VERSION.SDK_INT >= 33 && !WireShock.state(this).getBoolean("asked_notifications", false)
            && !MailNotifications.enabled(this)) {
            WireShock.state(this).edit().putBoolean("asked_notifications", true).apply();
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, 1);
        }
    }

    private void showSettings() {
        screen++;
        LinearLayout content = panel();
        TextView title = text("Connection & notifications", 28, ink);
        title.setTypeface(Typeface.DEFAULT, Typeface.BOLD);
        add(content, title, 0);
        add(content, text("Connected server", 14, muted), 24);
        add(content, text(origin, 17, ink), 4);
        Button change = button("Change server", false);
        change.setOnClickListener(view -> showConnection(true));
        add(content, change, 10);
        stats = text("", 17, ink);
        add(content, stats, 25);
        updateStats();
        Button notifications = button("Android notification settings", false);
        notifications.setOnClickListener(view -> startActivity(new Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
            .putExtra(Settings.EXTRA_APP_PACKAGE, getPackageName())));
        add(content, notifications, 12);
        Button test = button("Send a test notification", false);
        test.setOnClickListener(view -> {
            if (!MailNotifications.enabled(this)) {
                Toast.makeText(this, "Allow WireShock notifications in Android settings first.", Toast.LENGTH_LONG).show();
                return;
            }
            if (!AndroidPush.connected(this)) {
                Toast.makeText(this, "Live notifications aren’t connected yet. Check your server settings.",
                    Toast.LENGTH_LONG).show();
                AndroidPush.refresh(this);
                return;
            }
            String selected = origin;
            String owner = WireShock.state(this).getString("owner", "");
            verifier.execute(() -> {
                try {
                    new WireApi(selected).request("/api/push/android/test", owner,
                        new JSONObject().put("installation", AndroidPush.installation(this)));
                } catch (java.io.IOException | JSONException error) {
                    runOnUiThread(() -> Toast.makeText(this, "Test could not reach this device.",
                        Toast.LENGTH_LONG).show());
                }
            });
        });
        add(content, test, 10);
        Button refresh = button("Refresh inbox", false);
        refresh.setOnClickListener(view -> {
            showMail(null);
            web.reload();
            WireShock.schedule(this);
        });
        add(content, refresh, 10);
        Button back = button("Back to inbox", true);
        back.setOnClickListener(view -> showMail(null));
        add(content, back, 20);
    }

    private void updateStats() {
        if (stats == null) return;
        try {
            SharedPreferences state = WireShock.state(this);
            JSONObject snapshot = new JSONObject(state.getString("snapshot", "{}"));
            JSONObject accounts = snapshot.optJSONObject("accounts");
            String status = !MailNotifications.enabled(this) ? "Notifications off"
                : AndroidPush.connected(this) ? "Live notifications connected" : "Background notification checks on";
            if (accounts == null) {
                stats.setText(status);
                return;
            }
            int unread = snapshot.getInt("unread");
            stats.setText(getResources().getQuantityString(R.plurals.unread_messages, unread, unread)
                + " · " + getResources().getQuantityString(R.plurals.mailboxes, accounts.length(), accounts.length())
                + "\n" + status);
        } catch (JSONException error) {
            stats.setText("");
        }
    }

    private void showMail(String path) {
        screen++;
        stats = null;
        boolean create = web == null;
        if (create) createWeb();
        swap(chrome);
        if (create || path != null) web.loadUrl(origin + (path == null ? "/" : path));
    }

    private void createWeb() {
        chrome = new FrameLayout(this);
        chrome.setBackgroundColor(canvas);
        web = new WebView(this);
        WebSettings settingsWeb = web.getSettings();
        settingsWeb.setJavaScriptEnabled(true);
        settingsWeb.setDomStorageEnabled(true);
        settingsWeb.setAllowFileAccess(false);
        settingsWeb.setAllowContentAccess(false);
        settingsWeb.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        settingsWeb.setUserAgentString(settingsWeb.getUserAgentString() + USER_AGENT_SUFFIX);
        CookieManager.getInstance().setAcceptThirdPartyCookies(web, false);
        if (WebViewFeature.isFeatureSupported(WebViewFeature.WEB_AUTHENTICATION)) {
            WebSettingsCompat.setWebAuthenticationSupport(settingsWeb,
                WebSettingsCompat.WEB_AUTHENTICATION_SUPPORT_FOR_APP);
        }
        chrome.addView(web, new FrameLayout.LayoutParams(-1, -1));

        errorPanel = new LinearLayout(this);
        errorPanel.setOrientation(LinearLayout.VERTICAL);
        errorPanel.setGravity(Gravity.CENTER);
        errorPanel.setPadding(dp(24), dp(24), dp(24), dp(24));
        errorPanel.setBackgroundColor(canvas);
        add(errorPanel, text("Can’t reach your inbox", 24, ink), 0);
        add(errorPanel, text("Check your connection and try again.", 16, muted), 12);
        Button retry = button("Try again", true);
        retry.setOnClickListener(view -> {
            errorPanel.setVisibility(View.GONE);
            web.reload();
        });
        add(errorPanel, retry, 20);
        errorPanel.setVisibility(View.GONE);
        chrome.addView(errorPanel, new FrameLayout.LayoutParams(-1, -1));
        progress = new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
        progress.setIndeterminate(true);
        chrome.addView(progress, new FrameLayout.LayoutParams(-1, dp(3), Gravity.TOP));

        if (WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) {
            WebViewCompat.addWebMessageListener(web, "WireShockNative", java.util.Collections.singleton(origin),
                (view, message, source, mainFrame, reply) -> {
                    if (view != web || !mainFrame || !origin.equals(WireShock.origin(source.toString()))) return;
                    String data = message.getData();
                    if ("connection".equals(data)) {
                        showSettings();
                        return;
                    }
                    if (data != null && data.startsWith("theme:")) {
                        updateWebTheme(data);
                        return;
                    }
                    if ("signed-out".equals(data)) {
                        synchronized (WireShock.STATE_LOCK) {
                            WireShock.clearInbox(this);
                        }
                    }
                    WireShock.checkNow(this, "mail-session");
                });
        }
        web.setWebChromeClient(new WebChromeClient() {
            @Override public boolean onShowFileChooser(WebView view, ValueCallback<Uri[]> callback,
                                                       FileChooserParams params) {
                if (chosenFiles != null) chosenFiles.onReceiveValue(null);
                chosenFiles = callback;
                try {
                    startActivityForResult(params.createIntent(), 2);
                } catch (ActivityNotFoundException error) {
                    chosenFiles = null;
                    return false;
                }
                return true;
            }
        });
        web.setWebViewClient(new WebViewClient() {
            @Override public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                if (!request.isForMainFrame()) return false;
                Uri uri = request.getUrl();
                if (origin.equals(WireShock.origin(uri.toString()))) {
                    if ("/api/auth/google/start".equals(uri.getPath())) {
                        if (!finishingSignIn && request.hasGesture()) {
                            Uri authorize = AndroidSignIn.authorize(MainActivity.this, origin, uri.getQueryParameter("invite"));
                            try {
                                startActivity(new Intent(Intent.ACTION_VIEW, authorize));
                            } catch (ActivityNotFoundException ignored) {
                                AndroidSignIn.clear(MainActivity.this);
                                Toast.makeText(MainActivity.this, "Install a browser to sign in with Google.",
                                    Toast.LENGTH_LONG).show();
                            }
                        }
                        return true;
                    }
                    return false;
                }
                String scheme = uri.getScheme();
                if (request.hasGesture() && ("https".equals(scheme) || "http".equals(scheme) || "mailto".equals(scheme))) {
                    try {
                        startActivity(new Intent(Intent.ACTION_VIEW, uri));
                    } catch (ActivityNotFoundException ignored) {
                        Toast.makeText(MainActivity.this, "No app can open this link.", Toast.LENGTH_SHORT).show();
                    }
                }
                return true;
            }

            @Override public void onPageStarted(WebView view, String url, android.graphics.Bitmap favicon) {
                progress.setVisibility(View.VISIBLE);
                errorPanel.setVisibility(View.GONE);
            }

            @Override public void onPageFinished(WebView view, String url) {
                progress.setVisibility(View.GONE);
                applyWebInsets();
                view.evaluateJavascript("(() => { const read = " + READ_WEB_THEME + ";"
                    + "if (!window.wireShockThemeObserver) {"
                    + "window.wireShockThemeObserver = new MutationObserver(() => window.WireShockNative?.postMessage(read()));"
                    + "window.wireShockThemeObserver.observe(document.documentElement, {attributes:true,attributeFilter:['data-theme']});"
                    + "} return read(); })()", result -> {
                        if (view == web && result != null && result.startsWith("\"theme:") && result.endsWith("\"")) {
                            updateWebTheme(result.substring(1, result.length() - 1));
                        }
                    });
                WireShock.schedule(MainActivity.this);
            }

            @Override public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                if (request.isForMainFrame()) {
                    progress.setVisibility(View.GONE);
                    errorPanel.setVisibility(View.VISIBLE);
                }
            }

            @Override public void doUpdateVisitedHistory(WebView view, String url, boolean reload) {
                WireShock.schedule(MainActivity.this);
            }
        });
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == 2 && chosenFiles != null) {
            chosenFiles.onReceiveValue(WebChromeClient.FileChooserParams.parseResult(result, data));
            chosenFiles = null;
        }
    }

    @Override
    public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(request, permissions, results);
        if (request == 1) AndroidPush.refresh(this);
    }

    private LinearLayout panel() {
        setPanelPalette(webDark == null ? systemDark : webDark);
        ScrollView scroll = new ScrollView(this);
        scroll.setFillViewport(true);
        scroll.setClipToPadding(false);
        FrameLayout frame = new FrameLayout(this);
        frame.setPadding(dp(24), dp(36), dp(24), dp(28));
        frame.setBackground(new GradientDrawable(GradientDrawable.Orientation.TL_BR,
            new int[]{canvas, dark ? 0xff142642 : 0xfff9fcff}));
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        int width = Math.min(dp(480), getResources().getDisplayMetrics().widthPixels - dp(48));
        frame.addView(layout, new FrameLayout.LayoutParams(width, -2, Gravity.TOP | Gravity.CENTER_HORIZONTAL));
        scroll.addView(frame);
        swap(scroll);
        return layout;
    }

    private void swap(View view) {
        root.removeAllViews();
        root.addView(view, new FrameLayout.LayoutParams(-1, -1));
        if (view == chrome && webDark != null) setSystemBars(webThemeColor, webDark);
        else setSystemBars(canvas, dark);
        updateNavigationInset(navigationInset);
    }

    private void setPanelPalette(boolean useDark) {
        dark = useDark;
        ink = dark ? 0xffe8f2ff : 0xff0b1324;
        muted = dark ? 0xffb2c4dd : 0xff425b7b;
        surface = dark ? 0xff142642 : Color.WHITE;
        accent = dark ? 0xff7dd3fc : 0xff1558d6;
        canvas = dark ? 0xff0b1324 : 0xffedf5ff;
    }

    private void updateWebTheme(String message) {
        String[] parts = message.split(":", 3);
        if (parts.length != 3 || !("dark".equals(parts[1]) || "light".equals(parts[1]))) return;
        webDark = "dark".equals(parts[1]);
        String color = parts[2];
        webThemeColor = color.matches("#[A-Fa-f0-9]{6}") ? Color.parseColor(color)
            : webDark ? 0xff060b16 : 0xffe7effc;
        if (chrome != null && chrome.getParent() == root) setSystemBars(webThemeColor, webDark);
    }

    private void setSystemBars(int background, boolean darkSurface) {
        root.setBackgroundColor(background);
        if (Build.VERSION.SDK_INT < 35) getWindow().setStatusBarColor(background);
        // The first theme is applied before the content is attached to the window.
        int flags = View.SYSTEM_UI_FLAG_LAYOUT_STABLE | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION;
        if (!darkSurface) flags |= View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
        getWindow().getDecorView().setSystemUiVisibility(flags);
    }

    private void updateNavigationInset(int pixels) {
        navigationInset = pixels;
        if (root.getChildCount() == 0) return;
        View child = root.getChildAt(0);
        if (child == chrome) {
            applyWebInsets();
        } else {
            child.setPadding(0, 0, 0, pixels);
        }
    }

    private void applyWebInsets() {
        if (web == null) return;
        double cssPixels = Math.ceil(navigationInset / getResources().getDisplayMetrics().density);
        web.evaluateJavascript("document.documentElement.style.setProperty('--sab',"
            + "'max(env(safe-area-inset-bottom, 0px), " + cssPixels + "px)')", null);
    }

    private void add(LinearLayout layout, View view, int top) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(-1, -2);
        params.topMargin = dp(top);
        layout.addView(view, params);
    }

    private TextView text(String value, int size, int color) {
        TextView text = new TextView(this);
        text.setText(value);
        text.setTextSize(size);
        text.setTextColor(color);
        return text;
    }

    private Button button(String value, boolean primary) {
        Button button = new Button(this);
        button.setAllCaps(false);
        button.setText(value);
        button.setTextColor(primary ? Color.WHITE : accent);
        button.setTextSize(15);
        button.setMinHeight(dp(48));
        button.setMinimumHeight(dp(48));
        button.setPadding(dp(14), dp(8), dp(14), dp(8));
        GradientDrawable body = new GradientDrawable();
        body.setColor(primary ? 0xff1558d6 : surface);
        body.setCornerRadius(dp(12));
        if (!primary) body.setStroke(dp(1), dark ? 0xff385475 : 0xffceddf5);
        button.setBackground(new android.graphics.drawable.RippleDrawable(
            android.content.res.ColorStateList.valueOf(primary ? 0x33ffffff : 0x221d6bf3), body, null));
        return button;
    }

    private int dp(float value) {
        return Math.round(getResources().getDisplayMetrics().density * value);
    }

    @Override
    public void onBackPressed() {
        if (origin.isEmpty()) {
            super.onBackPressed();
        } else if (chrome == null || chrome.getParent() == null) {
            showMail(null);
        } else if (web.canGoBack()) {
            web.goBack();
        } else {
            super.onBackPressed();
        }
    }
}
