package com.quantpulse.terminal;

import android.app.PendingIntent;
import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.graphics.Color;
import android.widget.RemoteViews;
import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import org.json.JSONArray;
import org.json.JSONObject;

public class QuantPulseWidgetProvider extends AppWidgetProvider {
    public static final String ACTION_REFRESH = "com.quantpulse.terminal.ACTION_REFRESH_WIDGET";
    private static final ExecutorService EXEC = Executors.newSingleThreadExecutor();

    @Override
    public void onUpdate(Context context, AppWidgetManager mgr, int[] appWidgetIds) {
        refreshAll(context, mgr, appWidgetIds);
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        super.onReceive(context, intent);
        if (ACTION_REFRESH.equals(intent.getAction())) {
            AppWidgetManager mgr = AppWidgetManager.getInstance(context);
            int[] ids = mgr.getAppWidgetIds(new ComponentName(context, QuantPulseWidgetProvider.class));
            refreshAll(context, mgr, ids);
        }
    }

    private static void refreshAll(Context context, AppWidgetManager mgr, int[] ids) {
        if (ids == null || ids.length == 0) return;
        EXEC.execute(() -> {
            String baseUrl = ServerPrefs.getServerUrl(context);
            RemoteViews views = new RemoteViews(context.getPackageName(), R.layout.widget_quantpulse);

            Intent openIntent = new Intent(context, MainActivity.class);
            PendingIntent openPi = PendingIntent.getActivity(
                    context, 0, openIntent, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
            views.setOnClickPendingIntent(R.id.widget_root, openPi);

            Intent refreshIntent = new Intent(context, QuantPulseWidgetProvider.class);
            refreshIntent.setAction(ACTION_REFRESH);
            PendingIntent refreshPi = PendingIntent.getBroadcast(
                    context, 1, refreshIntent, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
            views.setOnClickPendingIntent(R.id.widget_refresh, refreshPi);

            try {
                URL url = new URL(baseUrl + "/api/v1/widget/summary");
                HttpURLConnection conn = (HttpURLConnection) url.openConnection();
                conn.setConnectTimeout(4000);
                conn.setReadTimeout(4000);
                if (conn.getResponseCode() == 200) {
                    StringBuilder sb = new StringBuilder();
                    try (BufferedReader br = new BufferedReader(
                            new InputStreamReader(conn.getInputStream(), StandardCharsets.UTF_8))) {
                        String line;
                        while ((line = br.readLine()) != null) sb.append(line);
                    }
                    JSONObject json = new JSONObject(sb.toString());
                    String status = json.optString("feedStatus", "live").toUpperCase();
                    views.setTextViewText(R.id.widget_title, "QuantPulse · " + status);

                    JSONArray syms = json.optJSONArray("symbols");
                    if (syms != null) {
                        bindRow(views, syms, 0, R.id.row1_sym, R.id.row1_price, R.id.row1_chg);
                        bindRow(views, syms, 1, R.id.row2_sym, R.id.row2_price, R.id.row2_chg);
                        bindRow(views, syms, 2, R.id.row3_sym, R.id.row3_price, R.id.row3_chg);
                    }
                    views.setTextViewText(R.id.widget_status, "Обновлено · " + baseUrl.replace("http://", ""));
                } else {
                    views.setTextViewText(R.id.widget_status, "HTTP " + conn.getResponseCode());
                }
            } catch (Exception e) {
                views.setTextViewText(R.id.widget_status, "Нет связи (" + baseUrl.replace("http://", "") + ")");
            }

            for (int id : ids) {
                mgr.updateAppWidget(id, views);
            }
        });
    }

    private static void bindRow(
            RemoteViews views, JSONArray syms, int idx, int symId, int priceId, int chgId) {
        if (idx >= syms.length()) return;
        JSONObject s = syms.optJSONObject(idx);
        if (s == null) return;
        String shortName = s.optString("shortName", "—");
        String priceFmt = s.optString("priceFormatted", "—");
        double chg = s.optDouble("change24hPct", 0.0);
        String chgText = String.format("%+.2f%%", chg);
        views.setTextViewText(symId, shortName);
        views.setTextViewText(priceId, priceFmt);
        views.setTextViewText(chgId, chgText);
        views.setTextColor(chgId, chg >= 0.0 ? Color.parseColor("#22C55E") : Color.parseColor("#EF4444"));
    }
}
