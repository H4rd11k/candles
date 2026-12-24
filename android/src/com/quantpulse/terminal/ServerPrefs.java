package com.quantpulse.terminal;

import android.content.Context;
import android.content.SharedPreferences;

public final class ServerPrefs {
    private static final String PREFS = "quantpulse_prefs";
    private static final String KEY_URL = "server_url";
    public static final String DEFAULT_LAN_URL = "http://172.21.114.246:8787";
    public static final String DEFAULT_USB_URL = "http://127.0.0.1:8787";

    private ServerPrefs() {}

    public static String getServerUrl(Context ctx) {
        SharedPreferences sp = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        String raw = sp.getString(KEY_URL, DEFAULT_LAN_URL);
        return normalizeUrl(raw);
    }

    public static void setServerUrl(Context ctx, String url) {
        SharedPreferences sp = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        sp.edit().putString(KEY_URL, normalizeUrl(url)).apply();
    }

    public static String normalizeUrl(String raw) {
        if (raw == null) return DEFAULT_LAN_URL;
        String s = raw.trim();
        if (s.isEmpty()) return DEFAULT_LAN_URL;
        if (!s.startsWith("http://") && !s.startsWith("https://")) {
            s = "http://" + s;
        }
        while (s.endsWith("/") && s.length() > 8) {
            s = s.substring(0, s.length() - 1);
        }
        return s;
    }
}
