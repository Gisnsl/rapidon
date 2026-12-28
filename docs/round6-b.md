# Round 6b (agent B) — الجزئيات المعلنة + React onChange

النطاق: `vendor/obscura/**`، `crates/rapidon-engine/**`،
`tests/round6_b_driver_test.py` (جديد). لم يُعدَّل
`crates/rapidon-webdriver` إطلاقًا (لا تمرير)، ولا
`docs/COMPLETION.md`.

## 1. React onChange — منجز ومختبَر (كان منجزًا في round5m، تحققنا عمليًا)

- ترتيب أحداث الإدخال في `crates/rapidon-engine/src/lib.rs`:
  keydown → beforeinput → mutation عبر native prototype setter
  (تجاوز React value tracker) → input → keyup.
- اختبار React/Next الحقيقي: **27/27**
  (`tests/testserver/test_react_next_real.py`): send_keys وActions
  وCDP insertText وBackspace وclear كلها تطلق onChange ويتحدث
  greeting — لا KNOWN-GAP.
- فحص جديد في round6_b يؤكد الترتيب حرفيًا مع قيمة الحقل عند كل
  حدث: `keydown:A: → beforeinput:A: → input:A:A → keyup:A:A …`.

## 2. D10 — توقيتات proxy وstealth

### Proxy (منجز، مقاس فعليًا)

النقل الموقوت (hyper) صار يتعامل مع proxy بنفسه بدل الرجوع
لـreqwest بمراحل null (`vendor/obscura/crates/obscura-net/src/timed_transport.rs`):

- HTTP proxy: absolute-form للهدف http (مع Proxy-Authorization
  من بيانات الاعتماد، ولا تظهر أبدًا في capture)، وCONNECT
  للهدف https ثم TLS للهدف عبر النفق.
- HTTPS proxy: TLS للبروكسي أولًا (ALPN http/1.1 فقط)، يُحسب
  داخل connectMs لا sslMs.
- SOCKS5 (DNS محلي محروس SSRF، يُرسل IP) وSOCKS5h (domain
  للبروكسي) مع user/pass auth، وSOCKS4/4a. لا fallback صامت
  أبدًا؛ proxy غير قابل للتحليل يرجع لreqwest ليُظهر
  InvalidProxy.
- تعريف المراحل: dnsMs = ما حلّله هذا الـprocess (هدف مباشر /
  مضيف البروكسي + هدف SOCKS المحلي؛ DNS عند البروكسي داخل
  handshake)؛ connectMs = TCP للبروكسي + handshake + TLS الهدف؛
  sslMs جزء منه (connectMs ≥ sslMs دائمًا)؛ send/wait/receive/
  total مقاسة كما في المباشر.
- مضيف البروكسي معفى من SSRF deny-set (endpoint يضبطه المشغّل؛
  proxy محلي 127.0.0.1 مشروع — سلوك reqwest السابق نفسه).
  الهدف يبقى محروسًا: SOCKS المحلي يحلّه تحت الحارس، وأهداف
  remote-DNS يفحصها validate_url قبل النقل (redirect لخاص
  يُحظر قبل طلب proxy ثانٍ — فحص I8 في round5_k).

مختبَر بخوادم proxy/SOCKS محلية حقيقية تسجّل ما رأته فعلًا
(round6_b): absolute-form + Proxy-Authorization، CONNECT
بهدف https محلي CA، SOCKS5h domain (atyp=3، dnsMs=0 لأنه
بعيد)، SOCKS5 IP (atyp=1/4، dns محلي مقاس)، SOCKS4a domain —
كل المراحل غير null وconnectMs ≥ sslMs > 0 لـhttps.

### Stealth (منجز بقدر الممكن، حدّ موثق)

`wreq_client.rs`: dnsMs مقاس عبر resolver مخصص (0 لـIP literal،
null عند pooled/remote)، وwait/receive/total/blocked مقاسة.
connect/ssl/send تبقى **null دائمًا**: BoringSSL داخل wreq
مغلق ولا يعرّض حدود TCP/TLS/send — أي رقم هنا سيكون مخترعًا.
توقيت redirect = hop أخير فقط (موثق). stealth مطفأ في
الـdriver أصلًا؛ التحقق `cargo check -p obscura-net --features
stealth` ناجح.

## 3. N2 — BiDi subresources + CSP nonce/hash

### إيقاف استجابات subresources (منجز)

`pause_subresource_response` في `obscura-js/src/ops.rs` يعالج
responseStarted/authRequired مع continueResponse (override
status/headers) وprovideResponse وfailRequest وcontinueWithAuth
(Basic/Digest MD5) وcancel. موصول بـ:

- صور/خطوط (RenderResourceFetcher، render+norender)
- parser scripts وstylesheets (تسلسلي قبل المعالجة) وmodule
  scripts في `obscura-browser/src/page.rs` /
  `module_loader.rs`
- fetch/XHR stealth (كان غير-stealth موصولًا من round5k)

مختبَر (round6_b): صورة continueResponse 299، سكربت parser
provideResponse، stylesheet failRequest (الصفحة تُحمّل والورقة
تُسقط)، module provideResponse، authRequired لصورة+سكربت مع
retry ببيانات الاعتماد.

### CSP nonce/hash (منجز)

بوابة CSP في page.rs: أولوية script-src-elem > script-src >
default-src؛ القيم تحتفظ بالحالة (nonce/hash حساسة لها)؛
nonce مطابق يسمح inline وخارجي بغض النظر عن host؛ hash
sha256/384/512 (base64 لنص السكربت بالضبط، sha2 أضيف
لـobscura-browser وهو في lockfile أصلًا)؛ unsafe-inline يُتجاهل
عند وجود nonce/hash (CSP3)؛ strict-dynamic يتجاهل
host/'self'/scheme؛ host source مع scheme يجب مطابقة scheme
الهدف؛ 'none' يمنع.

حدود معلنة: لا meta CSP، لا توجيهات أخرى (style/img/… خارج
بوابة السكربت)، لا eval، لا dynamic insertion، ولا trust
propagation لـstrict-dynamic (سكربت موثوق يُدخل سكربت آخر لا
يرث الثقة).

مختبَر: nonce صحيح/خاطئ/غياب + خارجي بـnonce وبدونه، hash
صحيح/نص مختلف، unsafe-inline مع nonce، strict-dynamic مع
'self'.

## 4. N5 — notificationclick + push خارجي

### notificationclick/notificationclose (منجز)

- `__obscura_sw_dispatch('notificationclick', …)` في
  bootstrap.js: يجد السجل بالـtag أو الأحدث، يتحقق من action،
  يطلق ExtendableEvent حقيقيًا في worker scope مع
  `{notification, action}` وينتظر waitUntil، ثم يغلق الإشعار.
  tag/action مجهول = خطأ صريح لا نجاح مزيف.
- `notification.close()` يطلق notificationclose.
- كائن الإشعار اكتمل: badge/image/lang/dir/renotify/
  requireInteraction/silent/vibrate/actions.
- API محرك: `Page::dispatch_notification_click(tag, action)`
  في rapidon-engine (لا تعديل webdriver؛ الربط ببروتوكول
  خارجي قرار الوكيل الأب إن أراده).

### Push خارجي (حدّ موثق + أقصى ممكن حقيقي)

لا توجد خدمة push خارجية يمكن أن تصل لهذا المحرك: endpoint
الاشتراك `https://push.rapidon.invalid/subscriptions/…` غير
قابل للتوجيه عمدًا، ولا FCM/autopush يقبل تسجيلًا من محرك
headless بلا هوية متصفح. تزيف خدمة ممنوع، فالحدّ هذا.

الممكن الحقيقي نُفّذ: اشتراك بمفتاح P-256 حقيقي (ECDH
P-256 نُفّذ في WebCrypto shim فوق BigInt — كان generateKey
يرفض ECDH وكان الاشتراك يقع على مفتاح عشوائي مزيف؛ أزيل
الـfallback)، المفتاح الخاص يُحفظ في مخزن التسجيل المحلي ولا
يُعرَض للصفحة، وفك تشفير RFC 8291 aes128gcm كامل
(ECDH+HKDF+AES-GCM، سجلات متعددة) عبر
`__obscura_sw_dispatch('push-encrypted', …, {bodyBase64})`.
مختبَر بمرسِل خارجي (Node crypto) شفّر إلى p256dh/auth
الاشتراك ففكّ المحرك وأوصل `encrypted-hello` لحدث push.
أي relay يشغّله المشغّل ويمرّر الجسم المشفر للأتمتة يحصل على
push حقيقي التشفير؛ ما لا يوجد هو قناة وصول شبكية للـendpoint
نفسه.

ملاحظة أمان معلنة: ECDH بـBigInt affine غير ثابت الزمن؛
مفاتيح لكل اشتراك/صفحة في محرك أتمتة headless، ولا ادعاء
مقاومة side-channel.

## 5. فحوص قديمة

round5_b/h/f/k كانت محدثة أصلًا في round5m (توقعات
responseStarted/dnsMs) — أعدنا تشغيلها كلها دون تخفيف (أدناه).
إصلاح واحد لزم: I8 في round5_k كشف أن حارس SSRF كان يحظر
مضيف البروكسي نفسه؛ أصلح في الكود (إعفاء endpoint المشغّل)
لا في الاختبار.

## 6. اختبارات وبناء (أعداد فعلية، 2026-12-26/27)

| Suite | النتيجة |
|---|---|
| tests/round6_b_driver_test.py (جديد، norender) | **32/32** |
| tests/round6_b_driver_test.py (render) | **32/32** |
| tests/testserver/test_react_next_real.py | **27/27** |
| tests/round5_k_driver_test.py | **49/49** |
| tests/round5_b_driver_test.py | **67/67** |
| tests/round5_h_driver_test.py | **59/59** |
| tests/round5_f_driver_test.py | **90/90** |
| tests/round4_driver_test.py | **80/80** |
| tests/round5_k_cdp_matrix.py (على render) | 22/23 — الفشل الوحيد فحص "screenshot honest error on norender" المتوقع عكسه على render |
| tests/round5_f_cdp_matrix.py | 52/54 supported (مصفوفة دعم) |
| cargo check obscura-net --features stealth | ناجح |
| cargo check obscura-js + obscura-browser | ناجح |

- Selenium Remote لم يُشغَّل (selenium غير مثبت؛ اختبار يدوي
  بتصميمه).
- nextest غير مثبت في البيئة؛ لم يُشغَّل `cargo test` على
  vendor التزامًا بـAGENTS.md (V8 isolate واحد/عملية).

بناء release (profile release، لا release-dist):
norender ‏92,659,816 B (stripped ‏70,817,632 B)،
render ‏123,049,896 B (stripped ‏98,981,744 B).
release-dist (fat LTO) لم يُبنَ في هذه الجولة؛ أرقام dist
السابقة ليست قابلة للمقارنة المباشرة مع هذه.
