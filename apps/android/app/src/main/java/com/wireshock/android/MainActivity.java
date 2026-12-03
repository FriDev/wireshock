package com.wireshock.android;

import android.app.Activity;
import android.app.NotificationManager;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.res.Configuration;
import android.net.Uri;
import android.os.Bundle;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.TextView;

import androidx.browser.customtabs.CustomTabColorSchemeParams;
import androidx.browser.customtabs.CustomTabsIntent;
import androidx.browser.trusted.TrustedWebActivityIntentBuilder;
import androidx.core.view.ViewCompat;
import androidx.core.view.WindowCompat;

import com.google.androidbrowserhelper.trusted.QualityEnforcer;
import com.google.androidbrowserhelper.trusted.TwaLauncher;

import java.net.URI;
import java.util.Locale;

public final class MainActivity extends Activity {
    private static final String HOSTED = "https://app.wireshock.com";
    private static final String CONNECTION = "com.wireshock.android.CONNECTION";
    private TwaLauncher launcher;
    private boolean launching;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        int nightMode = getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK;
        WindowCompat.getInsetsController(getWindow(), getWindow().getDecorView())
            .setAppearanceLightNavigationBars(nightMode != Configuration.UI_MODE_NIGHT_YES);
        SharedPreferences preferences = getSharedPreferences("wireshock", MODE_PRIVATE);
        if (!preferences.getBoolean("browser_delivery", false)) {
            getSystemService(NotificationManager.class).cancelAll();
            preferences.edit().putBoolean("browser_delivery", true).apply();
        }
        String savedOrigin = origin(preferences.getString("connection", ""));
        if (!CONNECTION.equals(getIntent().getAction()) && !savedOrigin.isEmpty()) {
            setContentView(R.layout.connection_opening);
            open(savedOrigin, preferences);
        } else {
            showPicker(preferences, savedOrigin);
        }
    }

    private void showPicker(SharedPreferences preferences, String savedOrigin) {
        setContentView(R.layout.connection);
        ViewCompat.setAccessibilityHeading(findViewById(R.id.connection_title), true);
        Button hosted = findViewById(R.id.hosted);
        hosted.setOnClickListener(view -> open(HOSTED, preferences));
        EditText address = findViewById(R.id.address);
        if (!HOSTED.equals(savedOrigin)) address.setText(savedOrigin);
        Button custom = findViewById(R.id.custom);
        address.setOnEditorActionListener((view, action, event) -> {
            if (action != EditorInfo.IME_ACTION_GO) return false;
            custom.performClick();
            return true;
        });
        custom.setOnClickListener(view -> {
            String raw = address.getText().toString().trim();
            String candidate = origin(raw);
            if (candidate.isEmpty() || !raw.matches("(?i)https://[^/?#]+/?")) {
                address.requestFocus();
                address.setError(getString(R.string.invalid_address));
                return;
            }
            address.setError(null);
            open(candidate, preferences);
        });
    }

    private void open(String origin, SharedPreferences preferences) {
        if (launching) return;
        setLaunching(true);
        launcher = new TwaLauncher(this);
        CustomTabColorSchemeParams light = browserColors(0xffe7effc, 0xfff4f7fd);
        CustomTabColorSchemeParams dark = browserColors(0xff101c2e, 0xff101b2a);
        TrustedWebActivityIntentBuilder browser = new TrustedWebActivityIntentBuilder(Uri.parse(origin))
            .setColorScheme(CustomTabsIntent.COLOR_SCHEME_SYSTEM)
            .setDefaultColorSchemeParams(light)
            .setColorSchemeParams(CustomTabsIntent.COLOR_SCHEME_LIGHT, light)
            .setColorSchemeParams(CustomTabsIntent.COLOR_SCHEME_DARK, dark);
        try {
            launcher.launch(browser, new QualityEnforcer(), null, () -> {
                preferences.edit().putString("connection", origin).apply();
                finish();
            });
            // The helper shows a dialog instead of launching when there is no browser.
            if (launcher.getProviderPackage() == null && !isFinishing()) {
                showBrowserUnavailable(preferences);
            }
        } catch (android.content.ActivityNotFoundException | SecurityException error) {
            showBrowserUnavailable(preferences);
        }
    }

    private void showBrowserUnavailable(SharedPreferences preferences) {
        setLaunching(false);
        if (findViewById(R.id.error) == null) {
            showPicker(preferences, origin(preferences.getString("connection", "")));
        }
        TextView message = findViewById(R.id.error);
        message.setText(R.string.browser_unavailable);
        message.setVisibility(View.VISIBLE);
    }

    private void setLaunching(boolean pending) {
        launching = pending;
        View progress = findViewById(R.id.opening);
        if (progress == null) return;

        EditText address = findViewById(R.id.address);
        if (pending) {
            getSystemService(InputMethodManager.class)
                .hideSoftInputFromWindow(address.getWindowToken(), 0);
            findViewById(R.id.error).setVisibility(View.GONE);
        }
        address.setEnabled(!pending);
        findViewById(R.id.hosted).setEnabled(!pending);
        findViewById(R.id.custom).setEnabled(!pending);
        progress.setVisibility(pending ? View.VISIBLE : View.GONE);
        if (pending) progress.announceForAccessibility(getString(R.string.opening));
    }

    private static CustomTabColorSchemeParams browserColors(int top, int bottom) {
        return new CustomTabColorSchemeParams.Builder()
            .setToolbarColor(top)
            .setNavigationBarColor(bottom)
            .setNavigationBarDividerColor(bottom)
            .build();
    }

    @Override
    protected void onRestart() {
        super.onRestart();
        setLaunching(false);
        if (launcher != null) {
            launcher.destroy();
            launcher = null;
        }
        if (findViewById(R.id.opening) == null && !isFinishing()) {
            SharedPreferences preferences = getSharedPreferences("wireshock", MODE_PRIVATE);
            showPicker(preferences, origin(preferences.getString("connection", "")));
        }
    }

    @Override
    protected void onDestroy() {
        if (launcher != null) launcher.destroy();
        super.onDestroy();
    }

    private static String origin(String input) {
        try {
            URI uri = URI.create(input.trim());
            int port = uri.getPort();
            if (!"https".equalsIgnoreCase(uri.getScheme()) || uri.getHost() == null
                || uri.getRawUserInfo() != null || port == 0 || port > 65535) return "";
            return "https://" + uri.getHost().toLowerCase(Locale.ROOT)
                + (port == -1 || port == 443 ? "" : ":" + port);
        } catch (IllegalArgumentException error) {
            return "";
        }
    }
}
