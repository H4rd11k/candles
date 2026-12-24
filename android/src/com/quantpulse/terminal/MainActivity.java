package com.quantpulse.terminal;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.DialogInterface;
import android.graphics.Color;
import android.graphics.Insets;
import android.os.Build;
import android.os.Bundle;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    private WebView webView;
    private LinearLayout errorOverlay;
    private TextView errorMsg;
    private boolean pageFailed = false;

    @SuppressLint("SetJavaScriptEnabled")
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.parseColor("#080C14"));

        webView = new WebView(this);
        webView.setBackgroundColor(Color.parseColor("#080C14"));
        WebSettings ws = webView.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setDatabaseEnabled(true);
        ws.setCacheMode(WebSettings.LOAD_DEFAULT);
        ws.setMixedContentMode(WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE);
        ws.setUseWideViewPort(true);
        ws.setLoadWithOverviewMode(true);
        webView.setWebChromeClient(new WebChromeClient());
        webView.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                if (!pageFailed) {
                    errorOverlay.setVisibility(View.GONE);
                    webView.setVisibility(View.VISIBLE);
                }
            }

            @Override
            public void onReceivedError(
                    WebView view, WebResourceRequest request, WebResourceError error) {
                if (request != null && request.isForMainFrame()) {
                    pageFailed = true;
                    showErrorOverlay(
                            "Нет связи с сервером:\n" + ServerPrefs.getServerUrl(MainActivity.this)
                                    + "\n\nУбедитесь, что ПК и телефон в одной Wi-Fi сети "
                                    + "(или выполнен adb reverse tcp:8787 tcp:8787).");
                }
            }
        });

        root.addView(webView, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        // Compact floating settings pill (bottom-right above tab bar, never overlaps status bar)
        TextView cfgBtn = new TextView(this);
        cfgBtn.setText("⚙");
        cfgBtn.setTextColor(Color.parseColor("#E2E8F0"));
        cfgBtn.setTextSize(14f);
        cfgBtn.setPadding(16, 8, 16, 8);
        cfgBtn.setBackgroundColor(Color.parseColor("#880D1422"));
        cfgBtn.setOnClickListener(v -> showServerConfigDialog());
        FrameLayout.LayoutParams cfgLp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        cfgLp.gravity = Gravity.BOTTOM | Gravity.END;
        cfgLp.bottomMargin = 190;
        cfgLp.rightMargin = 14;
        root.addView(cfgBtn, cfgLp);

        errorOverlay = buildErrorOverlay();
        errorOverlay.setVisibility(View.GONE);
        root.addView(errorOverlay, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        // Respect Android system bars & display cutouts so status bar icons remain legible
        // on dark #080C14 backdrop and web header / gear button never collide with clock/battery.
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                Insets bars = insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                v.setPadding(bars.left, bars.top, bars.right, bars.bottom);
            } else {
                v.setPadding(
                        insets.getSystemWindowInsetLeft(),
                        insets.getSystemWindowInsetTop(),
                        insets.getSystemWindowInsetRight(),
                        insets.getSystemWindowInsetBottom());
            }
            return insets;
        });

        setContentView(root);
        loadTerminal();
    }

    private LinearLayout buildErrorOverlay() {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setGravity(Gravity.CENTER);
        box.setBackgroundColor(Color.parseColor("#080C14"));
        box.setPadding(48, 48, 48, 48);

        TextView title = new TextView(this);
        title.setText("QuantPulse Terminal");
        title.setTextColor(Color.parseColor("#38BDF8"));
        title.setTextSize(20f);
        title.setGravity(Gravity.CENTER);
        box.addView(title);

        errorMsg = new TextView(this);
        errorMsg.setTextColor(Color.parseColor("#CBD5E1"));
        errorMsg.setTextSize(13.5f);
        errorMsg.setGravity(Gravity.CENTER);
        errorMsg.setPadding(0, 24, 0, 32);
        box.addView(errorMsg);

        Button retry = new Button(this);
        retry.setText("Повторить");
        retry.setOnClickListener(v -> loadTerminal());
        box.addView(retry);

        Button changeUrl = new Button(this);
        changeUrl.setText("Изменить адрес сервера");
        changeUrl.setOnClickListener(v -> showServerConfigDialog());
        box.addView(changeUrl);

        return box;
    }

    private void showErrorOverlay(String message) {
        errorMsg.setText(message);
        webView.setVisibility(View.INVISIBLE);
        errorOverlay.setVisibility(View.VISIBLE);
    }

    private void loadTerminal() {
        pageFailed = false;
        errorOverlay.setVisibility(View.GONE);
        webView.setVisibility(View.VISIBLE);
        webView.loadUrl(ServerPrefs.getServerUrl(this));
    }

    private void showServerConfigDialog() {
        final EditText input = new EditText(this);
        input.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        input.setText(ServerPrefs.getServerUrl(this));

        new AlertDialog.Builder(this)
                .setTitle("Сервер QuantPulse")
                .setMessage("LAN Wi-Fi: " + ServerPrefs.DEFAULT_LAN_URL
                        + "\nUSB (adb reverse): " + ServerPrefs.DEFAULT_USB_URL)
                .setView(input)
                .setPositiveButton("Сохранить", (DialogInterface d, int w) -> {
                    ServerPrefs.setServerUrl(this, input.getText().toString());
                    loadTerminal();
                })
                .setNeutralButton("USB (127.0.0.1)", (d, w) -> {
                    ServerPrefs.setServerUrl(this, ServerPrefs.DEFAULT_USB_URL);
                    loadTerminal();
                })
                .setNegativeButton("Отмена", null)
                .show();
    }

    @Override
    public void onBackPressed() {
        if (webView != null && webView.canGoBack()) {
            webView.goBack();
        } else {
            super.onBackPressed();
        }
    }
}
