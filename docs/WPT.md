# WPT — نتيجة مجموعة web-platform-tests الرسمية `webdriver/tests` مقابل rapidon-driver

> **القياس لا الادعاء.** الرقم الخام أدناه هو رقم WPT الذي يجب أن يرافق أي
> ذكر لـ«100%» (وهي 100% من مقام داخلي فقط، انظر `docs/COMPLETION.md`).
> لا يُكتب «100%» بدون هذا الرقم بجانبه.

## جولة الاستقرار/التوافق/الدقة/الأداء (round11) — بوابة التحقق النهائية (2026-12-28، render + norender)

أربعة عمال متوازون (استقرار، BiDi child-context، دقة، أداء) ثم بوابة
تحقق: بناء `release-dist` للنسختين من الشجرة النهائية (بصمة مصدر
قبل/بعد متطابقة)، كل حزم المشروع، WPT كاملة
(classic+bidi+interop) للنسختين بنفس حزام/شظايا جولة classic،
وقياس أداء هادئ. إصلاح بوابة واحد: تسلسل `return document` رجع
`{location: <href>}` (تغيير الدقة `{}` كسر
`execute_script/node::test_node_type[document]` ونسخته async —
انحداران حتميان في القياس الأول؛ أُصلح بأصغر تغيير في
`crates/rapidon-webdriver/src/main.rs` وحُدّث فحص
`accuracy_audit` المقابل، ثم أُعيد البناء والحزم وWPT كاملة على
الثنائيين النهائيين). ملف probe تشخيصي مؤقت تركه عامل الاستقرار
داخل شجرة WPT (`pointer_pause_probe.py`، يفشل دائمًا) نُقل إلى
المجلد الخام قبل القياس النهائي.

- render: ‏81,001,560 بايت (xz -9: ‏28,455,288)، SHA-256
  `4dc0a15065309667ba4899aaf0483753440aef3dd6b99b97f067d9d22665f07a`
  (جولة classic: 80,985,176، xz ‏28,446,148).
- norender: ‏61,262,928 بايت (xz -9: ‏15,740,676)، SHA-256
  `50799ad88bb0f4bc7bea8501061ad6bd83863731b970397f738fb4de953a88dd`
  (جولة classic: 61,246,544، xz ‏15,728,900).

| المحور | قبل | بعد render | بعد norender |
|---|---|---|---|
| classic | render ‏3950/3954 = 99.90%؛ norender ‏3748/3954 = 94.79% | **3951/3954 = 99.92%** (3 فشل، 0 خطأ) | **3749/3954 = 94.82%** (205 فشل، 0 خطأ) |
| bidi | render ‏5538/6942 = 79.78%؛ norender ‏5404/6942 = 77.85% (جولة 9؛ لم تُقَس norender في classic) | **5549/6942 = 79.93%** (1180 فشل، 212 خطأ، 1 متجاوز) | **5434/6942 = 78.28%** (1295 فشل، 212 خطأ، 1 متجاوز) |
| interop | render ‏22/28؛ norender ‏20/28 (جولة 9) | **22/28** (5 فشل، 1 خطأ) | **21/28** (6 فشل، 1 خطأ) |
| **المجموع** | render **9510/10924 = 87.06%**؛ norender **9122/10924 = 83.50%** (جولة 9) | **9522/10924 = 87.17%** | **9204/10924 = 84.25%** |

الخام في `docs/wpt-raw-2026-12-28-round11/` (JUnit لكل شظية
للنسختين + `analysis-render.txt`/`analysis-norender.txt` +
إعادة تشغيلات معزولة `final-*.xml` + سجلات البناء والحزم
والأداء وقياس ما قبل إصلاح البوابة). ملاحظات صدق:

- classic render الباقي 3 مقصودة بالتصميم فقط (status و
  repeat_new_session لحد 64 جلسة وtest_desired لتوافق
  Selenium 3)؛ مكاسب/انحدارات مقابل جولة classic: ‏+1/−0
  (المكسب `test_no_dblclick` المتقلب سابقًا، ناجح الآن في
  التشغيل الكامل). classic norender ‏+1/−0 والباقي 205
  باسمه في `analysis-norender.txt` (أغلبها بلا
  render/layout و`no_browsing_context`، منها الثلاثة
  المقصودة).
- bidi render ‏+12/−1: الستة الحتمية المصرحة في جولة classic
  أُصلحت كلها (`child_document_origin` ×4 و
  `subscribe_to_child_context_and_navigate_sibling_frame` ×2)
  مع `test_child` ×4 و`frame_tentative::test_iframe` وpointer
  متقلب. **انحدار حتمي جديد واحد مصرح**:
  `bidi.script.realm_created.realm_created::test_subscribe_to_child_context`
  يفشل معزولًا 3/3 على render و3/3 على norender النهائيين
  (تنقل إطار شقيق بـsrc لا يُصدر realmCreated للمشترك بسياق
  طفل)؛ لم يُصلَح في البوابة (ليس كسرًا بسطر واحد).
- bidi norender مقابل جولة 9 ‏+33/−3 وinterop ‏+1/−0.
  الثلاثة: `history_updated.user_context_tentative::test_user_context[new]`
  متقلب (نجح معزولًا 2/3)، و
  `input.perform_actions.pointer_mouse_drag::test_drag_and_drop_with_draggable_element[0]`
  و`[800]` حتميان معزولين في norender (3/3، عدد أحداث
  dragover فوق العتبة؛ render ناجح في التشغيل الكامل) —
  مصرحان بلا إصلاح بوابة. الصافي norender مقابل جولة 9
  ‏+82.
- حزم المشروع (28 حزمة): render كلها ناجحة (crash الثلاث
  ALL PASS، accuracy_audit ‏30/30،
  round11_bidi_child_context ‏11/11، round11_stability
  ‏60/60 exact ALL PASS، round7_address_space ‏30/30،
  round4 ‏80/80، 5b ‏67/67، 5f ‏92/92، 5h ‏59/59، 5k
  ‏50/50، 6b ‏32/32، selenium_remote ‏41/41، SDK ‏120 OK
  ‏(skipped=1)، XPath ‏93/93، parity ‏86/86 و22/22 و58/58،
  والباقي كما جولة classic). norender: crash الثلاث ALL
  PASS (crash_js_hostile بلا موت درايفر هذه المرة)،
  round11_stability ‏60/60، bidi_child_context ‏6/6،
  accuracy_audit ‏26/30 (4 فحوص نص مرئي/displayed بلا
  render؛ على ثنائي classic norender كانت 11/30)،
  selenium_remote ‏36/41 وSDK ‏118 + خطأ screenshot
  render-only +1 skipped، والباقي كما جولة classic معلنة
  الفروق render-only. مفسر الحزم python-standalone 3.12؛
  selenium/SDK استعارا site-packages من venv selenium
  (مفسر النظام فقد مكتبته القياسية json/uuid).
- أداء هادئ (bench_startup، 15 تكرارًا × جولتين، حمل
  ‏0.40–0.60، medians ms): render cold ‏6.8/6.6، session
  ‏1.7/1.4، first goto ‏34.8/32.8، warm goto ‏26.9/25.8،
  execute ‏4.3/4.4؛ norender cold ‏4.4/4.2، session
  ‏1.4/1.4، first goto ‏33.2/32.7، warm ‏25.7/25.2،
  execute ‏4.4/4.1. أساس round11-perf تحت حمل ~2.3 كان
  session ‏5.5/5.7 وexecute ‏8.7/8.4 — أثر accept الحاجب
  والحمل معًا، لا يُفصلان هنا. RSS وسيط (5 إطلاقات):
  render خامل ‏9,496KiB، جلسة ‏11,380، جلسة+execute
  ‏33,516؛ norender ‏8,976 / ‏10,476 / ‏31,608 (أساس
  round11-perf: ‏9,540/11,428 و‏9,084/10,844).
- **ليست 100% حرفيًا**: classic render ‏99.92% (3 مقصودة)،
  والمجموع render ‏87.17% وnorender ‏84.25%؛ bidi الباقي
  render ‏1393 غير ناجح منها bluetooth خارج النطاق بقرار
  المستخدم (external ‏110/374). لا تجميع معماريات ولا
  Release ولا رفع.

## جولة classic (round10) — التحقق النهائي (2026-12-28، render + norender)

خمسة عناقيد متوازية (print/screenshot، actions/click،
cookies/session، frames/windows/find، execute) ثم بوابة تحقق من
الصفر (محاولة سابقة انقطعت بـrestart drain وتركت سكربتات فقط بلا
بناءات ولا خام؛ وُثّق ذلك ولم يُعتمد منها شيء). بُنيا الثنائيان
`release-dist` من الشجرة المستقرة (بصمة مصدر قبل/بعد متطابقة،
`source-before2.txt`/`source-after2.txt` في المجلد الخام):

- render: ‏80,985,176 بايت (xz -9: ‏28,446,148)، SHA-256
  `cc572b9e325f2e0573fea64f1e80e0320006dc6fd3dec6dd63f6a06dc1fb0156`
  (جولة 9: 80,759,896، xz ‏28,374,972؛ final8: 80,673,880،
  xz ‏28,353,280).
- norender: ‏61,246,544 بايت (xz -9: ‏15,728,900)، SHA-256
  `679dada556f9f6c1a093a1e5d59f317744998a306299569e6d293a2b2f37b2b8`
  (جولة 9: 61,082,704، xz ‏15,685,816؛ final8: 60,996,688،
  xz ‏15,660,152).

الحزام حُدّث لبيئة WPT الرسمية (أسماء `web-platform.test` +
host-resolver + CA + مسارات pdf.js) واعتُمد. لقياس أثره وحده
أُعيد تشغيل classic كاملة على ثنائيي جولة 9 بالحزام الجديد:
render ‏3861 ← ‏3875 (+14 أثر حزام)، norender ‏3698 ← ‏3714
(+16)؛ والباقي أثر كود العناقيد.

| المحور | جولة 9 | ثنائي جولة 9 + حزام جديد | بعد render | بعد norender |
|---|---|---|---|---|
| classic | render ‏3861/3954 = 97.65%؛ norender ‏3698/3954 = 93.53% | render ‏3875/3954؛ norender ‏3714/3954 | **3950/3954 = 99.90%** (4 فشل، 0 خطأ) | **3748/3954 = 94.79%** (206 فشل، 0 خطأ) |
| bidi (render) | 5461/6942 = 78.67% | — | **5538/6942 = 79.78%** (1191 فشل، 212 خطأ، 1 متجاوز) | لم تُقَس هذه الجولة |
| interop (render) | 21/28 | — | **22/28** (5 فشل، 1 خطأ) | لم تُقَس |
| **المجموع render** | **9343/10924 = 85.53%** | — | **9510/10924 = 87.06%** | — |

الخام في `docs/wpt-raw-2026-12-28-classic/` (JUnit لكل شظية +
`analysis-render.txt`/`analysis-norender-classic.txt` + إعادة
تشغيلات معزولة `final-*.xml` + ثنائي جولة 9 بالحزام الجديد
`round9bin-*/` + سجلات الحزم والبناء والسرعة). ملاحظات صدق:

- classic render الباقي 4 فقط: ثلاثة مقصودة بالتصميم مصنفة —
  `classic.status.status::test_status_with_session_running_on_endpoint_node`
  (ready يبقى true مع جلسة تعمل، حد 64 جلسة)،
  `classic.new_session.default_values::test_repeat_new_session`
  (جلسة ثانية تُقبل لحد 64 بدل 500)،
  `classic.new_session.default_values::test_desired`
  (`desiredCapabilities` مقبول لتوافق Selenium 3) — ورابع متقلب
  `classic.perform_actions.pointer_pause_dblclick::test_no_dblclick`
  نجح معزولًا على الثنائي النهائي نفسه (2/2). مكاسب/انحدارات
  مقابل جولة 9: ‏+90/−1 (المتقلب)؛ الانحدارات الحتمية الجديدة
  في classic render: **صفر**.
- classic norender الباقي 206 باسمه وسببه في
  `analysis-norender-classic.txt`: ‏perform_actions ‏77 (هندسة
  layout/تمرير بلا render)، print ‏26 وtake_element_screenshot
  ‏21 وtake_screenshot ‏12 (unsupported معلنة بلا render)،
  ‏`test_no_browsing_context` ‏42 عبر المجلدات (لا `no such
  window` بلا سياق في norender)، element_click ‏12، والباقي
  موزع؛ منها الثلاثة المقصودة نفسها. مقابل جولة 9: ‏+51/−1،
  والواحد `pointer_modifier_click::test_modifier_click[shiftKey]`
  نجح معزولًا (9/9)؛ حتمي جديد: **صفر**.
- bidi render مقابل جولة 9: ‏+85/−8. اثنان متقلبان نجحا/تكررا
  على ثنائي جولة 9 معزولين (`pointer_mouse_modifier::
  test_control_click[ctrlKey]` نجح معزولًا؛
  `history_updated::test_history_url_update[#foo-#bar-replaceState]`
  يفشل معزولًا على الثنائيين). **ستة انحدارات حتمية جديدة
  مصرحة** (تنجح على ثنائي جولة 9 بالحزام الجديد وتفشل الآن،
  معزولة أيضًا): `browsing_context.capture_screenshot.
  child_navigable_tentative::test_child_document_origin` بأربعة
  متغيراتها (صورة الطفل تختلف) و`session.subscribe.contexts::
  test_subscribe_to_child_context_and_navigate_sibling_frame`
  بمتغيريه (URL حدث contextCreated ‏`about:blank` بدل URL
  التنقل). لم تُصلَح في بوابة التحقق (ليست كسر دمج واضحًا
  بسطر واحد)؛ الصافي bidi ‏+77 وinterop ‏+1 بلا انحدار.
- حزم المشروع: render كلها عند الأساس أو فوقه (crash_js_hostile
  وcrash_stress ‏ALL PASS؛ crash_recovery مصممة norender وترفض
  render صراحة؛ round4 ‏80/80، 5b ‏67/67، 5f ‏92/92، 5h ‏59/59،
  5k ‏50/50، 6b ‏32/32، selenium_remote ‏41/41، SDK ‏120 OK
  ‏(skipped=1)، XPath ‏93/93، parity ‏86/86 و22/22 و58/58،
  round10 الجديدة: print_screenshot ‏15/15، actions ‏17/17،
  execute ‏13/13، frame_window_find ‏20/20؛ round9_bidi_events
  ‏17/17، round9_classic ‏16/16، regression_shadow_dialog
  ‏11/11، round100_c1 ‏47/47، round7_bidi ‏51/51). norender:
  crash_recovery وcrash_stress ‏ALL PASS؛ crash_js_hostile مات
  الدرايفر مرة واحدة في التشغيل الأول (rc=-5 عند infinite-loop)
  ونجحت معزولة كاملة ALL PASS — متقلبة مصرحة لا حتمية؛
  الباقي كما جولة 9 (selenium_remote ‏36/41: ‏3 render-only +
  فشلا هندسة سابقان؛ SDK ‏118 + خطأ screenshot render-only
  +1 skipped؛ round9_classic ‏11/16؛ round10 actions ‏13/17
  بلا layout وprint_screenshot render-only؛ round100_c1
  وround7_bidi يتوقفان عند captureScreenshot unsupported
  المعلن؛ 5f ‏90/90 و5k ‏49/49 بفحوص render-only؛ والباقي
  كامل).
- سرعة فتح norender (bench_startup، 15 تكرارًا، medians):
  cold ‏9.2ms، session ‏5.6ms، first goto ‏36.2ms، warm goto
  ‏27.7ms — مطابقة لثنائي جولة 9 ظهرًا لظهر (9.4/5.6/35.7/26.0)
  فلا انحدار سرعة من الجولة، لكنها أبطأ من أساس BENCHMARK.md
  الموثق قديمًا (round4 بلا حمل: 3.9/1.2/20.1/13.8)؛ حالة VM
  مختلفة ولا يُدّعى غير المقاس.
- **ليست 100% حرفيًا**: classic render ‏99.90% (3 مقصودة +
  1 متقلب ناجح معزولًا)، والمجموع render ‏87.06%؛ bidi الباقي
  ‏1404 غير ناجح منها bluetooth خارج النطاق بقرار المستخدم
  (external ‏110/374). لا تجميع معماريات ولا Release ولا رفع.

## جولة 9 — التحقق وبوابة منع الانحدار (2026-12-28، render + norender)

بعد ثلاث مجموعات إصلاح متوازية (BiDi timeouts، Classic 139،
انحدارات الظل/الحوارات — تقاريرها `docs/round9-bidi-timeouts.md`
و`docs/round9-classic.md` و`tests/regression_shadow_dialog_test.py`)
وإصلاحات بوابة التحقق أدناه، بُنيا الثنائيان من الشجرة المستقرة
(profile `release-dist`، بصمة مصدر قبل/بعد البناء متطابقة) وشُغّلت
المجموعة كاملة بنفس الحزام والشظايا (`run_wpt.py`/`shards.json`،
مهلة 90s، `--allow-private-network`) على النسختين:

- render: ‏80,759,896 بايت (xz -9: ‏28,374,972)، SHA-256
  `e8d9d1fb9c6e13fbe825ace13464324f52e4c4a1877ec0c0d323003d7bb02b89`
  (قبل الجولة: 80,673,880، `6bd4abc5…e3605`).
- norender: ‏61,082,704 بايت (xz -9: ‏15,685,816)، SHA-256
  `98d56758c083bb94747c76c2a2794d2972b230aeff529fdc248f79e296e7aeb6`
  (قبل الجولة: 60,996,688، `7add63bd…0d85`). أول قياس WPT كامل
  لنسخة norender.

| المحور | قبل (final8 render) | بعد render | بعد norender |
|---|---|---|---|
| classic | 3815/3954 = 96.48% (139 فشل، 0 خطأ، 0 متجاوز) | **3861/3954 = 97.65%** (93 فشل، 0 خطأ، 0 متجاوز) | **3698/3954 = 93.53%** (256 فشل، 0 خطأ، 0 متجاوز) |
| bidi | 5270/6946 = 75.87% (1460 فشل، 216 خطأ، 0 متجاوز) | **5461/6942 = 78.67%** (1268 فشل، 212 خطأ، 1 متجاوز) | **5404/6942 = 77.85%** (1325 فشل، 212 خطأ، 1 متجاوز) |
| interop | 21/28 = 75.00% (6 فشل، 1 خطأ) | **21/28 = 75.00%** (6 فشل، 1 خطأ) | **20/28 = 71.43%** (7 فشل، 1 خطأ) |
| **المجموع** | **9106/10928 = 83.33%** | **9343/10924 = 85.53%** (1367 فشل، 213 خطأ، 1 متجاوز) | **9122/10924 = 83.50%** (1588 فشل، 213 خطأ، 1 متجاوز) |

الخام في `docs/wpt-raw-2026-12-28-round9/` (JUnit XML لكل شظية
للنسختين + `analysis-render.txt`/`analysis-norender.txt` + سكربتات
التشغيل + سجلات حزم المشروع). ملاحظات صدق:

- مقام bidi نقص 4 (6946 ← 6942): سجلات setup/teardown في JUnit
  تتغير مع عدد الأخطاء؛ النسب على مقام كل تشغيل.
- مكاسب/انحدارات render مقابل final8 بمفتاح classname+name
  (الناجح فقط إن كل سجلاته ناجحة): classic ‏+47/−1، bidi
  ‏+194/−3، interop ‏0/0. الانحدارات الأربعة كلها pointer
  متقلبة تحت حمل الشظايا ونجحت معزولة على الثنائي النهائي
  نفسه (XML في المجلد الخام `final-*.xml`):
  `classic.perform_actions.pointer_contextmenu::test_control_click[\ue009-ctrlKey]`،
  `bidi.input.perform_actions.pointer_mouse::test_move_to_position_in_viewport[y]`،
  `pointer_mouse_modifier::test_control_dblclick[\ue051-ctrlKey]`،
  `pointer_mouse_modifier::test_modifier_click[\ue053-metaKey]`.
  الانحدارات الحتمية الجديدة: **صفر**.
- norender أضعف من render في classic بـ163 (screenshot/print/
  هندسة layout بلا render) وفي bidi بـ57 وinterop بـ1؛ هذا أول
  قياس لها فلا خط أساس WPT سابقًا لها.
- إصلاحات بوابة التحقق نفسها (كلٌّ باختبار): synthetic
  subscribe-step يفوز على buffered القديم في
  contextCreated/realmCreated؛ preload عبر المحرك قبل سكربتات
  الصفحة مع حارس تطبيق واحد لكل مستند؛ ترتيب أحداث
  beforeRequestSent/responseStarted قبل authRequired مع إعادة
  استخدام request id في الحصاد؛ `network.removeIntercept`
  تُخدم خارج خيط الجلسة؛ تحرير كل الطلبات الموقوفة عند تنقل
  مشغول؛ تقليم الموقوفات الميتة (resolver مغلق بعد abort)
  وعدم تجويع حصاد الأحداث خلف إيقاف؛ `dragenter` قبل
  `dragleave` وفق نموذج HTML. اختبارا مشروع حُدّثا بتوقع
  موثق لا إضعاف: انتظار حدث beforeRequestSent المحجوب
  تحديدًا (buffered تُسلَّم عند الاشتراك — دلالة spec)،
  وproxy الافتراضي `{}` بالضبط (direct عند الطلب الصريح فقط).
- حزم المشروع على الثنائيين النهائيين: render كلها ناجحة
  (crash_js_hostile وcrash_stress ‏ALL PASS — 10,000 عملية/
  1,000 جلسة؛ crash_recovery مصممة norender وترفض render
  صراحة؛ round4 ‏80/80، 5b ‏67/67 عادت بعد تأثرها أثناء عمل
  BiDi الشبكي، 5f ‏92/92، 5h ‏59/59، 5k ‏50/50، 6b ‏32/32،
  XPath ‏93/93، parity ‏86/86 و22/22 و58/58، round100_c1
  ‏47/47، round7_bidi ‏51/51، round9_bidi_events ‏17/17،
  round9_classic ‏16/16، regression_shadow_dialog ‏11/11،
  SDK ‏120 اختبارًا OK ‏(skipped=1)، selenium_remote ‏41/41).
  norender: crash الثلاث ALL PASS، 5b ‏67/67 عادت (كانت
  63/67)، selenium_remote ‏36/41 (3 render-only معلنة +
  فشلا هندسة سابقان: rect تركيبي وclick offset)، SDK ‏118
  ناجحًا + خطأ screenshot render-only +1 skipped،
  round9_classic ‏11/16 (فحصا screenshot render-only + 3
  pen/touch بلا layout)، round100_c1 وround7_bidi يتوقفان
  عند captureScreenshot unsupported المعلن، والباقي كما
  render (5f ‏90/90 و5k ‏49/49 بفحوص render-only).
- الباقي باسمه: classic ‏93 فشلًا أعلاها print ‏17 و
  perform_actions ‏15 وnew_session ‏7 وget_all_cookies ‏7؛
  bidi ‏1480 غير ناجح منها bluetooth خارج النطاق بقرار
  المستخدم (external ‏110/374)، وsandbox realms ‏45+،
  ومهلات Future ‏55، وwindow/windowproxy ‏65. بحسب المجلد:
  network ‏1187/1437، script ‏1092/1325، browsing_context
  ‏1033/1289، emulation ‏550/827، input ‏646/736.
- **ليست 100% حرفيًا** في أي محور؛ الأرقام أعلاه هي الخام.
  لا تجميع معماريات ولا Release ولا رفع في هذه الجولة.

## إعادة تشغيل البنود الثمانية النهائية (2026-12-27، render النهائي)

بعد موجتي iframe child contexts وclassic A1+A3+A5 وBiDi B1+B3 وA2
(حوارات/beforeunload/idle pump) وB2+B5 (أحداث/شبكة)، شُغّلت المجموعة
كاملة (classic+bidi+interop) بنفس الحزام والشظايا (`run_wpt.py`/
`shards.json`، مهلة 90s، `--allow-private-network`) على الثنائي النهائي
render المبني من الشجرة الحالية (SHA-256
`6bd4abc5396a0448686e0c94a34a4fb5e56d7b748db6d4a8103b90e6765e3605`،
80,673,880 بايت، profile `release-dist`):

| المجموعة | قبل (جولة 100%) | بعد | فاشل | خطأ إعداد (error) |
|---|---|---|---:|---:|
| `webdriver/tests/classic` | 3289/3954 = 83.18% | **3815/3954 = 96.48%** | 139 | 0 |
| `webdriver/tests/bidi` | 3693/7171 = 51.50% | **5270/6946 = 75.87%** | 1460 | 216 |
| `webdriver/tests/interop` | 9/27 | **21/28 = 75.00%** | 6 | 1 |
| **المجموع** | **6991/11152 = 62.69%** | **9106/10928 = 83.33%** | 1605 | 217 |

النتيجة الخام في `docs/wpt-raw-2026-12-27-final8/` (JUnit XML لكل شظية +
`analysis.txt` + سكربتات التشغيل). ملاحظات صدق:

- المقامات تغيّرت (bidi ‏6946 مقابل 7171، interop ‏28 مقابل 27): JUnit
  يسجّل حالات setup/teardown الإضافية testcases؛ أخطاء bidi انهارت
  878 ← 216 فقلّت حالات teardown المسجلة. النسب على مقام كل تشغيل.
- شظية bidi part1 (continue_response+remove_intercept) قُسّمت ملفًا ملفًا
  مسبقًا كما في إعادة تشغيلها الموثقة في الجولة السابقة (علّقت >69 دقيقة
  كشظية واحدة)؛ نفس الاختبارات بلا تعديل. إعادة تشغيل خدمة أثناء wave2
  قتلت ملفين (add_intercept/contexts وurl_patterns) قبل كتابة XML،
  فأُعيد تشغيلهما فقط بنفس الحزام والمنافذ (`run_wpt_final8_resume.sh`
  في المجلد الخام) مع wave3 وinterop.
- البنود الثمانية بالأرقام المتبقية في الخام الجديد: A1 ‏`200==400`
  ‏55 ← **1** (`desiredCapabilities` مقبول عمدًا لتوافق Selenium 3)؛
  A2 alert/user_prompts ‏952/976 ← **970/976** (الباقي 6 cookies domain
  حدّ harness، أخطاء classic ‏0)؛ A3 أسماء أخطاء خاطئة ‏64 ← **0**
  mismatch (5 ذكر no-such/stale لأسباب أخرى)؛ A5 بقية classic **139**
  فشلًا (أعلاها script timeout ‏11 في print pageRanges/pdf.js، cookies
  ‏7، `window.render` ‏6)؛ B1 رسائل InvalidArgumentException ‏807 ←
  **41**؛ B2 مهلات ‏492 ← **284** (Future did not resolve ‏201)؛
  B3 ‏`assert False` ‏217 ← **72**؛ B5 بقية bidi **1676** غير ناجح
  منها bluetooth ‏254 (**خارج النطاق بقرار المستخدم**) وunsupported
  أخرى (sandbox ‏45+، per-context prompt ‏24، scrollbar/scripting/
  text-layout/viewport-meta/DPR بأسطح محرك غير موجودة موثقة في
  COMPLETION_100.md). بحسب المجلد: network ‏1131/1441، script
  ‏1046/1325، browsing_context ‏1010/1289، emulation ‏542/827،
  input ‏631/736، external ‏110/374 (bluetooth).
- **ليست 100% حرفيًا** في أي محور؛ الأرقام أعلاه هي الخام.
- نسخة norender لم تُقَس في WPT؛ الرقم لنسخة render فقط.

## إعادة تشغيل جولة 100% (2026-12-27، الثنائي النهائي render)

شُغّلت المجموعة كاملة (classic+bidi+interop) بنفس الحزام والشظايا
(`run_wpt.py`/`shards.json`، مهلة 90s، `--allow-private-network`) على
الثنائي النهائي render المبني من الشجرة الحالية
(SHA-256 `b169a402409ad8d629dd00ccbc06d8c4dd5fe8f7c3ed8e76a0e8e0cb5cffc23c`،
80,313,432 بايت، profile `release-dist`):

| المجموعة | قبل (v2) | بعد | فاشل | خطأ إعداد (error) |
|---|---|---|---:|---:|
| `webdriver/tests/classic` | 1331/3973 = 33.50% | **3289/3954 = 83.18%** | 665 | 0 |
| `webdriver/tests/bidi` | 1375/7000 = 19.64% | **3693/7171 = 51.50%** | 2600 | 878 |
| `webdriver/tests/interop` | 9/27 | **9/27** | 18 | 0 |
| **المجموع** | **2715/11000 = 24.68%** | **6991/11152 = 62.69%** | 3283 | 878 |

النتيجة الخام في `docs/wpt-raw-2026-12-27-100/` (JUnit XML لكل شظية +
`analysis.txt` + سكربتات التشغيل). ملاحظات صدق:

- المقامات تغيّرت قليلًا عن v2 (classic ‏3954 مقابل 3973، bidi ‏7171
  مقابل 7000): JUnit يسجّل حالات setup/teardown الإضافية testcases في
  بعض الشظايا (خصوصًا أخطاء teardown في network). الرقم المعتمد هو
  المنفَّذ فعليًا في XML، والنسب محسوبة على مقام كل تشغيل كما هو.
- شظية bidi ‏part1 (continue_response+remove_intercept) علّقت >69 دقيقة
  تحت توازي 8 عمليات بعد إكمال 221/224 نتيجة، فقُتلت وأُعيد تشغيلها
  ملفًا ملفًا بنفس الحزام؛ ملف `remove_intercept.py` نفسه أكمل في
  الإعادة (241s: ‏2 فشل + 1 نجاح + 3 أخطاء teardown). لا اختبار حُذف
  أو عُدّل؛ التجزئة في الحزام فقط وموثقة في سكربتات المجلد الخام.
- أعلى أسباب classic المتبقية (665): `assert 200 == 400` ‏55 (كان 616)،
  `assert False` ‏75، أسماء أخطاء no-such/stale ‏64، `assert 200 == 500`
  ‏39، مهلات 32، والباقي موزع (عناصر/ظل مغلق/نوافذ/طباعة/مفاتيح).
  `assert 500 == 400` أصبح **0** (كان 106)، وعنقود الحوارات انهار:
  أخطاء classic كلها **0** (كانت 389) واختبارات alert/user_prompts
  ‏952/976.
- أعلى أسباب bidi المتبقية (3478): مهلات أحداث/مستقبلات 492 (منها
  `Future did not resolve` ‏386)، أخطاء no-such ‏694 (أغلبها سياقات
  iframe فرعية غير موجودة في الدرايفر)، `assert False` ‏217، مفاتيح
  ناقصة في أشكال الأحداث/النتائج 194، bluetooth ‏254 (**خارج النطاق
  بقرار المستخدم**)، unsupported أخرى 126 (منها sandbox ‏48 وper-context
  prompt ‏24)، IndexError ‏123، غياب `isBlocked` في أحداث الشبكة 113.
  SyntaxError في سكربتات الاختبار: **2** (كان ~407). بحسب المجلد:
  network ‏430/1640، script ‏626/1325، browsing_context ‏699/1315،
  emulation ‏539/827، input ‏511/736.
- interop لم يتغير: 9/27 (مراجع window/frame مشتركة classic↔BiDi).
- نسخة norender لم تُقَس في WPT؛ الرقم لنسخة render فقط.

## إعادة التشغيل النهائية (2026-12-27، بعد إصلاحات الجولة كلها)

شُغّلت المجموعة كاملة على الثنائي النهائي render
(SHA-256 `3a1c9cd8d28225157a82d5e4ca2bced432ed38cb4e097fc56db6041279d64b47`،
80,047,192 بايت، `--allow-private-network`، `ulimit -v unlimited`) بعد
إصلاح الأسباب الجذرية الثلاثة من التشغيل الأول (`Cache-Control: no-cache`،
شكل `webSocketUrl` بصيغة W3C، قراءة جسم https بلا Content-Length):

| المجموعة | الكلي | ناجح | فاشل | خطأ إعداد (error) | متخطى |
|---|---:|---:|---:|---:|---:|
| `webdriver/tests/classic` | 3973 | **1331 (33.50%)** | 2253 | 389 | 0 |
| `webdriver/tests/bidi` | 7000 | **1375 (19.64%)** | 5276 | 349 | 0 |
| `webdriver/tests/interop` | 27 | **9** | 17 | 1 | 0 |
| **المجموع** | **11000** | **2715 (24.68%)** | 7546 | 739 | 0 |

النتيجة الخام في `docs/wpt-raw-2026-12-27-final/` (JUnit XML لكل شظية +
`analysis.txt` + سكربتات التشغيل/التحليل). ملاحظات صدق:

- عدّاد JUnit يختلف قليلًا عن التشغيل الأول (classic 3973 مقابل 3989،
  bidi 7000 مقابل 6941): حالات setup/teardown الإضافية تُسجَّل testcases
  في بعض الشظايا. الرقم المعتمد هو المنفَّذ فعليًا في XML.
- شظية bidi رقم 1 (network/storage/log/errors، 1880 اختبارًا) كانت بطيئة
  جدًا تسلسليًا (اختبارات اعتراض تنتظر أحداثًا؛ ~270 اختبارًا في 38 دقيقة)،
  فقُسّمت على 8 عمليات متوازية ثم قُسّم `add_intercept` على ملفاته الستة —
  نفس الاختبارات بلا أي تعديل، الحزام فقط. الذاكرة كانت شبه ممتلئة أثناء
  التوازي (8 درايفرات)، واختبارات حساسة للتوقيت قد تتأثر.
- أعلى أسباب classic الآن: `assert 200 == 400` (616، مدخلات غير صالحة
  تُقبَل)، عنقود الحوارات user_prompts (~969: script timeout 296 +
  unexpected alert 296 + setup 204 + `unhandledPromptBehavior "ignore"`
  غير مدعوم 155)، اسم خطأ خاطئ stale/no-such (114+28)، `assert 500 == 400`
  (106). عنقود https الثابت (~380) اختفى بعد الإصلاح.
- أعلى أسباب bidi: غياب `InvalidArgumentException` عند مدخلات غير صالحة
  (1225)، مهلات أحداث BiDi (576+327)، `assert False` (332)،
  unsupported معلنة (bluetooth 188، per-context prompt 88، partition 87،
  sandbox 53، scrollbar 53)، وأخطاء SyntaxError في سكربتات الاختبار
  المُرسلة للمحرك (172+165+70).
- نسخة norender لم تُقَس في WPT؛ الرقم لنسخة render فقط. حدود الحزام
  (دومين alt، لا DNS حقيقي) كما في التشغيل الأول أدناه.

## التشغيل الأول (2026-12-27، قبل الإصلاحات — للتاريخ)

### الأرقام الخام (تشغيل 2026-12-27)

| المجموعة | الكلي | ناجح | فاشل | خطأ إعداد (error) | متخطى |
|---|---:|---:|---:|---:|---:|
| `webdriver/tests/classic` | 3989 | **74 (1.86%)** | 3289 | 626 | 0 |
| `webdriver/tests/bidi` | 6941 | **0 (0%)** | 0 | 6941 | 0 |
| `webdriver/tests/interop` | 27 | **1** | 0 | 26 | 0 |
| **المجموع** | **10957** | **75 (0.68%)** | 3289 | 7593 | 0 |

النتيجة الخام محفوظة في `docs/wpt-raw-2026-12-27/` (JUnit XML لكل شظية +
سجلات pytest والدرايفر + `analysis.txt` + سكربتا التشغيل والتحليل).

## الثنائي المُختبَر (لقطة ثابتة، وكلاء آخرون كانوا يعدّلون الكود بالتوازي)

- `rapidon-driver` نسخة render (default features؛ لقطة شاشة PNG حقيقية 5494 بايت)
- SHA-256: `0617232a5966cbe7f50a05cd64e6b55b05f9172221e9ce4cdb0ef053bc84b6df`
- الحجم 80,039,000 بايت؛ بُني 2026-12-27 07:38 UTC، نُسخ للاختبار 07:39 UTC
- التشغيل: `--allow-private-network` مع `ulimit -v unlimited`
- **المنسق يعيد القياس على الثنائيات النهائية**؛ هذا الرقم لقطة زمنية موثقة الهاش.

## طريقة التشغيل (بدون تعديل أي اختبار)

- WPT clone ضحل sparse (`webdriver` + `common` + `tools`)، commit
  `2a34bc4097b344a32dc006ce0cf3932e97ea7712` (2026-12-26).
- الاختبارات كما هي بفيكستشرزها الرسمية (`tests.support.*`) وعميل
  `tools/webdriver` الرسمي؛ الحزام فقط يشغّل wptserve (http+https بشهادة
  `tools/certs`) والدرايفر، ويكتب `WDSPEC_CONFIG_FILE` الذي تتوقعه
  الفيكستشرز (`acceptInsecureCerts: true`، دومين `alt` على 127.0.0.2).
- 4 شظايا متوازية لكل مجموعة (درايفر + wptserve لكل شظية)، مهلة 90 ثانية
  للاختبار الواحد تُسجَّل فشلًا عند التعليق بدل إيقاف التشغيل كله.
- `pytest -o python_files=*.py -o asyncio_mode=auto` (أسماء ملفات WPT ليست
  `test_*.py`، واختبارات bidi غير متزامنة).
- ملاحظة عدد: `--collect-only` عدّ classic = 3954 وbidi = 6941؛ التنفيذ
  الفعلي سجّل classic = 3989 في JUnit. الرقم المعتمد هنا هو المنفَّذ.

## لماذا الرقم منخفض؟ ثلاثة أسباب جذرية تحجب الباقي

1. **هيدر `Cache-Control` (يحجب 1421 اختبار classic وحده):** الدرايفر يعيد
   `no-store` وWPT (والمواصفة) تتوقع `no-cache` بالضبط
   (`assert 'no-cache' == headers['cache-control']`). فحص الهيدر هو **آخر**
   خطوة في `assert_success`، أي أن هذه الـ1421 كان كود الحالة والقيمة فيها
   صحيحين وسقطت على الهيدر فقط. إصلاح سطر واحد يحرّر قياسًا حقيقيًا.
2. **شكل `webSocketUrl` يمنع bidi كاملة (6941):** الدرايفر يعيد
   `ws://127.0.0.1:PORT/session/{id}/bidi` وعميل WPT الرسمي يتحقق أن آخر
   مقطع في الرابط هو معرّف الجلسة نفسه، فيرمي
   `ValueError: WebSocket URL ... doesn't match session id` قبل أي اختبار.
   الجلسة نفسها تُنشأ بنجاح (200) — العطل في شكل الرابط فقط. لم نعدّل العميل
   أو الاختبارات لتجاوزه؛ القياس الصادق: 0 من 6941 قابلة للتشغيل حاليًا.
3. **تنقّل https لملفات ثابتة يفشل في قراءة الجسم (≈380):** صفحات wptserve
   الثابتة (`/common/blank.html`، `support/html/*.html`) تُخدَم بلا
   `Content-Length` (إغلاق الاتصال يحدّد الجسم)، والدرايفر يعيد
   `unknown error: failed to navigate ... Failed to read body: error reading
   a body from connection`. تحققنا يدويًا: `inline.py` (بـContent-Length)
   يعمل، والملف الثابت يفشل — عطل متانة HTTP حقيقي في الدرايفر.

## أعلى 20 سبب فشل/خطأ في classic (من 3915 غير ناجح)

| العدد | السبب |
|---:|---|
| 1421 | هيدر `cache-control: no-store` بدل `no-cache` فقط (الحالة والقيمة صحيحتان) |
| 610 | `assert 200 == 400` — مدخلات غير صالحة تُقبَل بدل رفضها بـ400 |
| 265 | `unexpected alert open` — حوار مفتوح يعترض الأمر |
| 258 | `script timeout` — async script لا يستدعي callback (حوارات user_prompts) |
| 188 | خطأ إعداد: فشل تنقّل https إلى `test_actions.html` (قراءة الجسم) |
| 174 | خطأ إعداد: حوار `"cheese"` مفتوح من اختبار سابق |
| 155 | خطأ إعداد: `unhandledPromptBehavior "ignore" not supported` |
| 112 | فشل تنقّل https إلى `/common/blank.html` (قراءة الجسم) |
| 108 | `'stale element reference' == 'no such element'` — اسم خطأ خاطئ |
| 106 | `assert 500 == 400` — خطأ خادم بدل invalid argument (print وغيره) |
| 58 | خطأ إعداد: فشل تنقّل https إلى `frames.html` (قراءة الجسم) |
| 38 | `assert 200 == 500` |
| 28 | `assert 404 == 400` |
| 28 | `'stale element reference' == 'no such shadow root'` |
| 26 | `no such shadow root` لعنصر في shadow tree مغلقة |
| 17 | خطأ teardown: `No space left on device` (بيئة: /tmp ممتلئ 86% أثناء التشغيل) |
| 16 | فشل تنقّل https إلى `beforeunload.html` (قراءة الجسم) |
| 15 | `assert '' == 'true'` — boolean attributes |
| 13 | `assert False` — maximize/restore window |
| 12 | خطأ teardown: حوار `"cheese"` مفتوح |

عنقود الحوارات (user_prompts) وحده ≈ 852 (265+258+174+155)، وعنقود تنقّل
https الثابت ≈ 380. التفصيل الكامل لكل مجلد في `analysis.txt` الخام.

## حدود التشغيل (ما لم يُشغَّل ولماذا)

- **bidi لم تُشغَّل فعليًا** (6941 خطأ إعداد) بسبب شكل `webSocketUrl` أعلاه؛
  إصلاحه شرط لأي رقم bidi.
- دومين `alt` على 127.0.0.2 و`www` على نفس 127.0.0.1 (لا DNS حقيقي
  لـ`*.web-platform.test`) — اختبارات cross-origin/subdomain قد تختلف عن
  بيئة WPT الرسمية.
- 17 خطأ `No space left on device` من امتلاء `/tmp` أثناء التشغيل المتوازي
  (بيئة، لا درايفر) — تُعاد بعد الإصلاحات مع `TMPDIR` على القرص.
- نسخة norender لم تُقَس؛ الرقم لنسخة render فقط.
- الشظايا المتوازية تتشارك 4 أنوية مع بناءات وكلاء آخرين؛ اختبارات حساسة
  للتوقيت قد تتأثر، والمهلة 90s سجّلت التعليق فشلًا لا حذفًا.
- لا اختبار ضُعّف أو حُذف أو عُدّل توقعه؛ الحزام حول الاختبارات فقط.

## إعادة التشغيل

```bash
# داخل target/wpt (clone + الحزام)، بعد نسخ الثنائي المراد قياسه:
cp <rapidon-driver> rapidon-driver-under-test && sha256sum rapidon-driver-under-test
./run_shards.sh classic && ./run_shards.sh bidi
python3 analyze.py classic bidi
```
