package com.lingzidev.xiaochengyouxi;

import android.content.Context;
import com.tencent.mm.opensdk.modelbase.BaseResp;
import com.tencent.mm.opensdk.modelmsg.SendAuth;
import com.tencent.mm.opensdk.openapi.IWXAPI;
import com.tencent.mm.opensdk.openapi.WXAPIFactory;
import java.security.SecureRandom;

/**
 * WeChat login authorization. The app only obtains the one-time code; the server exchanges it
 * with the AppSecret. Each request carries a random state that the callback must echo.
 */
public final class WechatAuth {
  public interface Callback {
    void code(String code);

    void failed(String message);
  }

  private static IWXAPI api;
  private static String pendingState;
  private static Callback pending;

  private WechatAuth() {}

  public static synchronized IWXAPI api(Context context) {
    if (api == null) {
      api = WXAPIFactory.createWXAPI(context.getApplicationContext(), BuildConfig.WECHAT_APP_ID, true);
      api.registerApp(BuildConfig.WECHAT_APP_ID);
    }
    return api;
  }

  static boolean installed(Context context) {
    try {
      return api(context).isWXAppInstalled();
    } catch (RuntimeException error) {
      return false;
    }
  }

  /** Opens WeChat for authorization; the result arrives on the main thread via callback. */
  static boolean request(Context context, Callback callback) {
    byte[] bytes = new byte[12];
    new SecureRandom().nextBytes(bytes);
    StringBuilder state = new StringBuilder("orange_");
    for (byte b : bytes) state.append(String.format("%02x", b));
    SendAuth.Req req = new SendAuth.Req();
    req.scope = "snsapi_userinfo";
    req.state = state.toString();
    synchronized (WechatAuth.class) {
      pending = callback;
      pendingState = req.state;
    }
    if (api(context).sendReq(req)) return true;
    synchronized (WechatAuth.class) {
      pending = null;
      pendingState = null;
    }
    return false;
  }

  public static void deliver(int errCode, String code, String state) {
    Callback callback;
    String expected;
    synchronized (WechatAuth.class) {
      callback = pending;
      expected = pendingState;
      pending = null;
      pendingState = null;
    }
    if (callback == null) return;
    String message =
        errCode == BaseResp.ErrCode.ERR_OK
            ? (expected != null && expected.equals(state) && code != null && !code.isEmpty() ? null : "微信授权失败，请重试")
            : errCode == BaseResp.ErrCode.ERR_USER_CANCEL ? "已取消微信登录"
            : errCode == BaseResp.ErrCode.ERR_AUTH_DENIED ? "微信授权被拒绝" : "微信授权失败，请重试";
    new android.os.Handler(android.os.Looper.getMainLooper())
        .post(() -> {
          if (message == null) callback.code(code);
          else callback.failed(message);
        });
  }
}
