# 微信登录

微信开放平台移动应用 AppID `wx673b0662af0b97b4`（写在 `android/app/build.gradle` 的 `WECHAT_APP_ID`）。AppSecret 只在服务端：`ORANGE_WECHAT_APP_SECRET`（`/etc/orange-rewards/server.env`，本地副本 `private/server.env`）。两个环境变量都设置后，`/api/config` 的 `auth.wechat_login` 为 `true`，App 登录页才显示“微信登录”。

开放平台登记的 Android 包名 `com.lingzidev.xiaochengyouxi`，应用签名 `af6b7794a26285b2ba5c1cc654f05344`（发布证书 MD5，小写无冒号）。调试包也用发布证书签名时才能完成微信授权。

## 流程

1. App 调起微信授权（`SendAuth`，scope `snsapi_userinfo`，随机 state），回调在 `wxapi/WXEntryActivity`，校验 state 后把一次性 code 交给登录页。
2. `POST /api/auth/wechat {code}`：服务端用 AppSecret 换取 openid/unionid。
   - 已关联账号：直接返回登录会话（与手机号登录相同：处理待绑定邀请、记录登录行为、30 天会话）。
   - 未关联：返回 `{need_phone:true, wechat_ticket, expires_in:600}`，App 进入“绑定手机号（可选）”页。
3. 可选绑定手机号：`POST /api/auth/wechat/bind-phone {wechat_ticket, phone, code}`（短信 purpose=login，错误次数计入与短信登录相同的 IP+手机号防暴力计数和算术验证码）。手机号已注册则把微信关联到该账号；未注册则新建账号（与短信登录自动注册一致）。
4. 跳过：`POST /api/auth/wechat/skip-phone {wechat_ticket}` 新建无手机号账号，`users.phone` 存占位 `wx:<随机>`，对用户隐藏。
5. 无手机号账号（微信账号、用户名账号）可在“设置 → 绑定手机号”绑定：`POST /api/me/phone {phone, code}`（短信 purpose=bind）。已被其他账号使用的手机号拒绝绑定，不做账号合并。
6. 设置中的“微信”：`POST /api/me/wechat {code}` 绑定，`DELETE /api/me/wechat` 解绑。没有手机号的微信账号不能解绑（否则无法再登录）。

## 规则

- 一个微信（openid）最多关联一个账号，一个账号最多关联一个微信（表 `wechat_links`）。
- ticket 只存 SHA-256 摘要，10 分钟有效，用后删除。
- 微信接口错误码只写服务端日志；用户只看到“微信授权失败，请重试”或“微信授权已失效，请重新点击微信登录”。
- 账号注销审核通过时删除微信关联。
- 隐私政策 1.9 起在 SDK 清单列出“微信开放平台 OpenSDK”。
