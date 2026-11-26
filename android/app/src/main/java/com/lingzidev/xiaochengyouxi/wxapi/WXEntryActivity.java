package com.lingzidev.xiaochengyouxi.wxapi;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import com.lingzidev.xiaochengyouxi.WechatAuth;
import com.tencent.mm.opensdk.modelbase.BaseReq;
import com.tencent.mm.opensdk.modelbase.BaseResp;
import com.tencent.mm.opensdk.modelmsg.SendAuth;
import com.tencent.mm.opensdk.openapi.IWXAPIEventHandler;

/** Receives the WeChat SDK result and hands the one-time code to {@link WechatAuth}. */
public class WXEntryActivity extends Activity implements IWXAPIEventHandler {
  @Override
  protected void onCreate(Bundle savedInstanceState) {
    super.onCreate(savedInstanceState);
    handle(getIntent());
  }

  @Override
  protected void onNewIntent(Intent intent) {
    super.onNewIntent(intent);
    setIntent(intent);
    handle(intent);
  }

  private void handle(Intent intent) {
    try {
      if (!WechatAuth.api(this).handleIntent(intent, this)) finish();
    } catch (RuntimeException error) {
      finish();
    }
  }

  @Override
  public void onReq(BaseReq req) {
    finish();
  }

  @Override
  public void onResp(BaseResp resp) {
    if (resp instanceof SendAuth.Resp) {
      SendAuth.Resp auth = (SendAuth.Resp) resp;
      WechatAuth.deliver(auth.errCode, auth.code, auth.state);
    }
    finish();
  }
}
