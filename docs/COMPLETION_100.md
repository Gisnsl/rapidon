# RAPIDON — مقام 100% الصارم (جولة ما بعد v2، 2026-12-27)

> أمر المستخدم: «اريدها كامل 100% وبعدين نقول لك جمعهم بالكامل» —
> لا إعادة بناء معماريات ولا رفع حتى يقول هو. هذه الجولة قياس وإصلاح
> على Linux x86_64 (norender+render) فقط.
>
> **قواعد المقام:** النسبة تُحسب بقلب البنود من ❌ إلى ✅ بدليل قياس،
> لا بتحرير العنوان. لا بند يُستبعد صامتًا: كل مستبعد ⛔ له سبب مكتوب
> بجانبه. لا تعديل لاختبارات WPT ولا تزييف ردود. أي «100%» تُذكر
> بجانبها أرقام WPT الخام.

## نتيجة جولة الاستقرار/التوافق/الدقة/الأداء (round11) — بوابة التحقق النهائية (2026-12-28)

أربعة عمال متوازون ثم بوابة تحقق من الصفر على الثنائيين
النهائيين. الأرقام الخام الكاملة في `docs/WPT.md` (قسم
round11) والخام في `docs/wpt-raw-2026-12-28-round11/`.

- [x] WPT classic render ‏99.90% ← **99.92%** (3951/3954؛
  الباقي 3 مقصودة بالتصميم فقط، و`test_no_dblclick`
  المتقلب ناجح في التشغيل الكامل)؛ norender ‏94.79% ←
  **94.82%** (3749/3954، 205 باقية مسماة). انحدارات
  classic الحتمية الجديدة: **صفر** في النسختين.
- [x] WPT bidi render ‏79.78% ← **79.93%** (5549/6942؛
  الستة الحتمية المصرحة في جولة classic أُصلحت كلها)،
  interop ‏22/28 ثابت، المجموع render ‏87.06% ←
  **87.17%** (9522/10924). norender كاملة أول مرة منذ
  جولة 9: bidi **78.28%** (5434/6942)، interop ‏21/28،
  المجموع **84.25%** (9204/10924؛ جولة 9: 83.50%).
  ليست 100% حرفيًا.
- [ ] صفر انحدارات حتمية جديدة — **لم يتحقق كاملًا**:
  واحد render مصرح
  (`script.realm_created::test_subscribe_to_child_context`،
  معزول 3/3+3/3) واثنان norender مقابل جولة 9
  (`pointer_mouse_drag` draggable ‏[0]/[800]، معزول 3/3؛
  render ناجح)؛ ومتقلب واحد نجح معزولًا 2/3
  (`history_updated` user_context norender). إصلاح بوابة
  واحد نُفّذ: `return document` رجع `{location: <href>}`
  بعد أن كسر تغيير الدقة اختباري WPT حتميين، وأُعيد
  القياس كاملًا على الثنائيين النهائيين.
- [x] حزم المشروع (28): render كلها ناجحة (crash الثلاث
  ALL PASS، accuracy ‏30/30، bidi_child_context ‏11/11،
  stability ‏60/60، address_space ‏30/30، round4 ‏80/80،
  5b ‏67/67، 5f ‏92/92، 5h ‏59/59، 5k ‏50/50، 6b ‏32/32،
  selenium_remote ‏41/41، SDK ‏120 OK، XPath ‏93/93،
  parity ‏86/86 و22/22 و58/58)؛ norender crash الثلاث
  ALL PASS وstability ‏60/60، وaccuracy ‏26/30 (4 بلا
  render؛ كانت 11/30 على ثنائي classic norender)،
  والباقي كما جولة classic معلنة الفروق render-only.
- [x] الحجوم: render ‏81,001,560 بايت (xz -9:
  ‏28,455,288، SHA-256 `4dc0a150…f07a`)، norender
  ‏61,262,928 (xz -9: ‏15,740,676، `50799ad8…8dd`)؛
  الزيادة عن جولة classic ‏+16,384 لكل نسخة. أداء هادئ
  (حمل 0.40–0.60، medians ms، جولتان): render cold
  ‏6.8/6.6، session ‏1.7/1.4، first goto ‏34.8/32.8،
  warm ‏26.9/25.8، execute ‏4.3/4.4؛ norender cold
  ‏4.4/4.2، session ‏1.4/1.4، first ‏33.2/32.7، warm
  ‏25.7/25.2، execute ‏4.4/4.1. RSS جلسة ‏11,380KiB
  render و‏10,476 norender.
- الباقي مسمى في `docs/WPT.md`: classic render ‏3
  مقصودة، norender ‏205، bidi render ‏1393 غير ناجح
  منها bluetooth خارج النطاق بقرار المستخدم، وثلاثة
  انحدارات حتمية مصرحة أعلاه. لا تجميع معماريات ولا
  Release ولا رفع حتى يقول المستخدم.

## نتيجة جولة classic (round10) — التحقق النهائي (2026-12-28)

خمسة عناقيد classic متوازية ثم بوابة تحقق من الصفر (محاولة
سابقة انقطعت بـrestart drain؛ تركت سكربتات فقط). الأرقام الخام
الكاملة في `docs/WPT.md` (قسم جولة classic) والخام في
`docs/wpt-raw-2026-12-28-classic/`.

- [x] WPT classic render ‏97.65% ← **99.90%** (3950/3954؛
  الباقي 3 مقصودة بالتصميم — status وrepeat_new_session لحد
  64 جلسة وtest_desired لتوافق Selenium 3 — + ‏1 متقلب نجح
  معزولًا)؛ norender ‏93.53% ← **94.79%** (3748/3954، 206
  باقية مسماة أغلبها بلا render/layout و`no_browsing_context`).
  أثر الحزام الرسمي الجديد وحده مقاس على ثنائيي جولة 9:
  render ‏+14 وnorender ‏+16؛ الباقي كود.
- [x] WPT bidi render ‏78.67% ← **79.78%** (5538/6942)،
  interop ‏21/28 ← **22/28**، المجموع render ‏85.53% ←
  **87.06%** (9510/10924). ليست 100% حرفيًا.
- [ ] صفر انحدارات حتمية جديدة — **لم يتحقق في bidi**: ستة
  مصرحة (`capture_screenshot.child_navigable_tentative::
  test_child_document_origin` ×4 و`session.subscribe.contexts::
  test_subscribe_to_child_context_and_navigate_sibling_frame`
  ×2؛ تنجح على ثنائي جولة 9 بالحزام الجديد). classic
  بانحدار حتمي جديد **صفر** في النسختين (متقلبان نجحا
  معزولين). crash_js_hostile norender مات الدرايفر مرة
  (rc=-5) ونجحت معزولة ALL PASS — متقلبة مصرحة.
- [x] حزم المشروع render كلها عند الأساس أو فوقه (round4
  ‏80/80، 5b ‏67/67، 5f ‏92/92، 5h ‏59/59، 5k ‏50/50، 6b
  ‏32/32، selenium_remote ‏41/41، SDK ‏120 OK، XPath ‏93/93،
  parity ‏86/86 و22/22 و58/58، round10 ‏15/15 و17/17 و13/13
  و20/20، crash ALL PASS عدا crash_recovery المصممة
  norender)؛ norender كما جولة 9 معلنة الفروق render-only.
- [x] الحجوم: render ‏80,985,176 بايت (xz -9: ‏28,446,148،
  SHA-256 `cc572b9e…0156`)، norender ‏61,246,544 (xz -9:
  ‏15,728,900، `679dada5…2b8`)؛ الزيادة عن جولة 9 ‏+225,280
  و+163,840. سرعة فتح norender مطابقة لثنائي جولة 9 ظهرًا
  لظهر (cold ‏9.2ms، session ‏5.6، first goto ‏36.2، warm
  ‏27.7 medians) وأبطأ من أساس round4 الموثق — مصرح.
- الباقي مسمى في `docs/WPT.md`: classic render ‏4، norender
  ‏206، bidi ‏1404 غير ناجح منها bluetooth خارج النطاق
  بقرار المستخدم. لا تجميع معماريات ولا Release ولا رفع
  حتى يقول المستخدم.

## نتيجة جولة 9 — التحقق وبوابة منع الانحدار (2026-12-28)

ثلاث مجموعات إصلاح متوازية (BiDi timeouts، Classic 139، انحدارات
الظل/الحوارات) ثم بوابة تحقق: بناء render وnorender من الشجرة
المستقرة، إعادة كل حزم المشروع، وإعادة WPT كاملة على النسختين.
الأرقام الخام الكاملة في `docs/WPT.md` (قسم جولة 9) والخام في
`docs/wpt-raw-2026-12-28-round9/`.

- [x] WPT classic ‏96.48% ← **97.65%** render (3861/3954، 93
  فشلًا)؛ norender أول قياس **93.53%** (3698/3954).
- [x] WPT bidi ‏75.87% ← **78.67%** render (5461/6942، 1268
  فشلًا + 212 خطأ + 1 متجاوز)؛ norender **77.85%** (5404/6942).
- [x] WPT interop ‏21/28 ثابت render؛ norender ‏20/28.
- [x] المجموع ‏83.33% ← **85.53%** render (9343/10924)؛
  norender **83.50%** (9122/10924). ليست 100% حرفيًا.
- [x] صفر انحدارات حتمية جديدة: مكاسب/انحدارات render مقابل
  final8 ‏classic ‏+47/−1 وbidi ‏+194/−3 وinterop ‏0/0،
  والأربعة pointer متقلبة نجحت معزولة على الثنائي النهائي.
- [x] الاستقرار أولًا: crash suites ALL PASS على النسختين
  (crash_recovery مصممة norender وترفض render صراحة)؛
  crash_stress ‏10,000 عملية/1,000 جلسة.
- [x] حزم المشروع: render كلها عند خط الأساس أو فوقه (5b
  ‏67/67 وSDK ‏120 OK عادتا بعد تأثرهما أثناء عمل BiDi
  الشبكي، selenium_remote ‏41/41 بعد 40/41)؛ norender ‏5b
  ‏67/67 بعد 63/67، selenium ‏36/41 كما هو معلن (3
  render-only + فشلا هندسة سابقان).
- [x] الحجوم: render ‏80,759,896 بايت (xz -9: ‏28,374,972،
  SHA-256 `e8d9d1fb…2b89`)، norender ‏61,082,704 (xz -9:
  ‏15,685,816، `98d56758…aeb6`)؛ الزيادة عن final8 ‏+86,016
  و+86,016 بايت على الترتيب.
- الباقي مسمى في `docs/WPT.md`: classic ‏93 (print ‏17،
  perform_actions ‏15)، bidi ‏1480 غير ناجح منها bluetooth
  خارج النطاق بقرار المستخدم. لا تجميع معماريات ولا Release
  ولا رفع حتى يقول المستخدم.

## خط الأساس (بداية الجولة، من docs/WPT.md)

| المحور | قبل |
|---|---|
| WPT classic | 1331/3973 = 33.50% |
| WPT bidi | 1375/7000 = 19.64% |
| WPT interop | 9/27 |
| WPT المجموع | 2715/11000 = 24.68% |
| حزم المشروع | round4 80/80، 5b 67/67، 5f 92/92، 5h 59/59، 5k 50/50، 6b 32/32، selenium_remote 41/41، SDK 120، XPath 93/93، parity 86/86 و22/22 و58/58 |

## بنود المقام

### A. عناقيد WPT classic (بالحجم من analysis.txt)
- [ ] A1 قبول مدخلات غير صالحة `assert 200 == 400` (~616) — تحقق صارم من الوسائط في كل أمر W3C.
  - تقدم مقاس (عامل A1+A3+A4، 2026-12-27): تحقق صارم في `crates/rapidon-webdriver/src/main.rs` فقط
    (actions/capabilities/timeouts/window-rect/print/new-window/cookie/frame/script-args/webauthn-credential؛
    جسم فارغ = null فيُرفض في الأوامر ذات الوسائط). مجموعة WPT الفرعية المعنية (1459 اختبارًا:
    perform_actions/invalid، new_session/*، set_window_rect، set_timeouts، print، new_window،
    add_cookie، switch_to_frame/*، execute(_async)_script/arguments، وأوامر عنصر/ظل مختارة):
    قبل 527/1459 ← بعد 1272/1459 على ثنائي render ‏SHA-256 ‏4731bb68… (يشمل عمل عمال آخرين متزامن).
    perform_actions/invalid وحده: 108/424 ← 424/424؛ new_session: ‏82/330 ← 325/330.
    الباقي في المجموعة الفرعية مسمى: تفاعلية/تعطيل العناصر (محرك، A5)، بحث الظل link-text/closed
    (محرك، A5)، pageRanges في الطباعة (محرك)، حالة نافذة rect، أسماء وسوم SVG،
    `desiredCapabilities` مقبول عمدًا لتوافق Selenium 3 (موثق في docs/WEBDRIVER.md؛ اختبار WPT واحد)،
    اسم إطار نصي مقبول عمدًا لـSDK بايثون (اختبار WPT واحد)، إطار/نافذة مغلقة = `no such window`
    يحتاج سطح حيوية إطار من المحرك (خارج main.rs)، GPC ‏`/privacy` غير منفذ (لا سطح محرك، لا نجاح مزيف).
    القلب الكامل للبند بانتظار إعادة تشغيل classic الكاملة (F2).
  - تقدم إضافي مقاس (عامل A1+A3+A4 لاحق، 2026-12-27، main.rs فقط): GPC ‏`/privacy` منفذ فعليًا
    (حالة جلسة + ترويسة `Sec-GPC: 1` على كل النوافذ عبر سطح extra-headers؛ غير البولياني ← 400
    invalid argument)، قدرة `userAgent` الحقيقية في رد الجلسة، `signCount: null` مقبول في تحقق
    WebAuthn (حفظه null في الرد يحتاج webauthn.rs). مجموعة فرعية معرفة بدقة (1448 اختبارًا:
    perform_actions/invalid + new_session كاملة + set_window_rect/set+from_minimized +
    set_timeouts/set + print/{background,orientation,printcmd} + new_window/{new,new_tab,new_window} +
    add_cookie/add + switch_to_frame كاملة + execute(_async)_script/arguments +
    element_click/{click,shadow_dom} + find(_elements)_from_{element,shadow_root}/find +
    get_element_{shadow_root,text}/get + webauthn/add_credential/{invalid,add} +
    global_privacy_control كاملة): خط أساس الخام لنفس المسارات 478/1448 ← قبل تعديلات هذا
    العامل 1296/1448 (render ‏c19a514c…) ← بعدها **1307/1448** (render ‏60ef79c0…، 80,313,432 بايت؛
    norender ‏3208045e…، 60,652,624 بايت، دخان GPC/UA/find/frame ناجح). GPC ‏0/8 ← 8/8.
    الباقي 141 مسمى أغلبه خارج A1/A3/A4: حوارات object-form ‏33 (A2)، ظل closed/link-text ‏14+،
    print pageRanges/background/orientation ‏17 (محرك)، window-rect حالة/مفتاح
    `rapidon:windowState` الموثق ‏8، arguments window/frame refs ‏12 (محرك)، نص/ظل ‏9،
    webauthn add ‏3 (webauthn.rs: ترميز credentialId وlargeBlob وحفظ signCount null)،
    وإطار مغلق (انظر A3). `200==400` المتبقي في المجموعة 2 فقط (desiredCapabilities واسم
    الإطار النصي، مقبولان عمدًا أعلاه) و`500==400` ‏0.
- [ ] A2 عنقود الحوارات user_prompts (~969: script timeout، unexpected alert، setup، `unhandledPromptBehavior "ignore"`).
  - تقدم مقاس (مجموعة `classic/*/user_prompts.py` كاملة، 49 ملفًا، نفس حزام run_wpt):
    قبل 14/949 (590 failure + 345 error؛ script timeout ‏294، unexpected alert ‏294،
    setup بحوار متبقٍ ‏172، `ignore` غير مدعوم 155، teardown ‏18) ← بعد **912/931**
    (19 failure، 0 error) على ثنائي release ‏`24509e9e…7496` (يشمل عمل عمال متزامن).
  - السبب الجذري: السلوك كان يُطبق عند فتح الحوار لا عند الأمر التالي. الآن دلالات W3C:
    الحوار يبقى مفتوحًا ويجمّد JS دائمًا؛ accept/dismiss عند الأمر التالي يحسمان ثم يُنفذ،
    accept/dismiss-and-notify يحسمان ويفشل الأمر بـ`unexpected alert open` مع
    `data: {"text": …}` دون تنفيذ، `ignore` مدعوم ويترك الحوار ويفشل الأمر بنفس الشكل.
    الأمر المُطلِق للحوار ينجح (execute/execute_async يُجهضان بنجاح `null` بلا script
    timeout)، والأوامر المعفاة (get window handle(s)/get+set timeouts/switch window/
    release actions/alert endpoints) تنجح والحوار مفتوح عبر مرايا مشتركة. BiDi
    `userPromptHandler` accept/dismiss وحده الحسم الفوري عند الفتح (`prompt_auto_handle`)،
    وBiDi evaluate ينتظر الحسم ويرجع النتيجة الحقيقية. إصلاحات مرافقة: هوية مراجع
    العناصر/الظل مستقرة (WeakMap)، تنقل execute_async المعلق يُضخ بعد callback،
    send-text لغير prompt ← `element not interactable`، alert بلا نافذة حالية ←
    `no such window`. لا تعديل vendor/obscura (التجميد موجود أصلًا) ولا اختبارات WPT.
  - عدم انحدار: round4 ‏80/80 على نفس الثنائي؛ مجلدات accept/dismiss/get/send alert
    ‏82/86 (الباقي 4 `test_unexpected_alert`: مؤقّت صفحة أثناء خمول الجلسة لا يُضخ —
    حدّ محرك عام، لا حوار). round5_b لم يكتمل على الثنائي المتزامن (فشل BiDi مبكر من
    عمل آخر قبل قسم الحوارات)؛ selenium_remote لم يُعد تشغيله هنا (لا selenium في بيئة
    القياس؛ ملحوظة A4 ‏39/41 على ثنائي متزامن وسيط تحتاج إعادة تحقق في F1).
  - الباقي داخل المجموعة مسمى وغير حواري: get_all_cookies ‏6 (domain ‏127.0.0.1/
    sameSite Lax مقابل web-platform.test/None)، fullscreen_window ‏6 وminimize_window ‏6
    (حالة نافذة بعد التنفيذ)، perform_actions ‏1 (`test_dismissed_beforeunload`: نقر
    actions على رابط لا ينتنقل). حدود معلنة: switch frame/parent frame وأوامر CDP
    (عدا handleJavaScriptDialog) أثناء حوار مفتوح ترجع `unexpected alert open` وتترك
    الحوار؛ لا حوار beforeunload حقيقي في المحرك (اختباراته تنجح لغيابه)؛ شكل قدرة
    BiDi object ‏`{"default": …}` غير محلل. القلب بانتظار F2.
  - تقدم A2 الختامي مقاس (2026-12-27، render ‏`3ed26c93…`، يشمل عمل عمال
    متزامن): ضخ مؤقتات الصفحة أثناء خمول الجلسة (idle pump على wakers
    الحقيقية، قابل للإلغاء عند وصول أمر) فتفتح الحوارات المؤجلة؛
    beforeunload حقيقي (vendor gate قبل مهلة التنقل، sticky activation،
    classic قبول تلقائي دائمًا، BiDi handler صريح accept/dismiss/ignore
    مع أحداث opened/closed بسياق المالك إطارًا كان أو نافذة،
    `browsingContext.close promptUnload`، إغلاق نافذة/حذف جلسة).
    مجموعة classic ‏`*/user_prompts.py` ‏49 ملفًا + alert dirs +
    unhandled_prompt_behavior: ‏1003/1014 (الباقي: cookies domain ‏6
    حدّ harness ‏127.0.0.1 مقابل web-platform.test، وobject-form
    beforeunload ‏5 شهادة HTTPS غير موثوقة لأن الاختبار يحذف
    acceptInsecureCerts عمدًا — لا إضعاف TLS). أسطح classic المرافقة
    (element_click/send_keys/perform_actions key+pointer+touch+wheel/
    print/cookies/back+forward/shadow): ‏526/693 ← 648/693 على نفس
    المجموعة المعرفة (بعدها إصلاحات BiDi prompt إضافية)؛ print
    pageRanges بأعداد صفحات دقيقة بمسبار PDF (‏[] ‏10، ‏2-4 ‏3، ‏9- ‏2،
    ‏-2 ‏2، ‏7 ‏1، مختلطة ‏5) واختبارات pdf.js محجوبة بغياب
    `/print_pdf_runner.html`+`/_pdf_js` من harness. الباقي مسمى في
    تقرير A2 (navigate target/close، select option عبر HTTPS،
    touch properties جزئيًا، history iframe child/inserted/fragment
    forward، print pdf.js، cookies domain).
- [ ] A3 أسماء أخطاء خاطئة stale/no-such/shadow (~142).
  - تقدم مقاس (نفس المجموعة الفرعية أعلاه): تتبع مراجع معروفة (نافذة+إطار) في main.rs؛
    معرّف غير معروف/ظل/نافذة أو إطار آخر ← `no such element`/`no such shadow root`،
    ظل منفصل المضيف ← `detached shadow root`، والمنفصل المعروف يبقى `stale element reference`.
    في المجموعة الفرعية: stale-بدل-no-such ‏46 ← 3، stale-بدل-shadow ‏28 ← 0.
    الباقي مسمى: تصادم معرّفات `el-N` بين النوافذ (نفس المعرّف صادر في نافذتين) يحتاج ترجمة
    معرّفات على مستوى الجلسة، وإطار مغلق ← `no such window` يحتاج سطح محرك؛ القلب بانتظار F2.
  - تقدم إضافي مقاس (نفس العامل اللاحق): ترجمة معرّفات classic على مستوى الجلسة منفذة في
    main.rs (معرّفات فريدة للجلسة للعناصر/الظلال، ترجمة نتائج find/active/execute/shadow/
    property ومدخلات أوامر العنصر/find-scope/script-args/actions/frame؛ نفس المرجع في نفس
    النافذة+الإطار يرجع نفس المعرّف فتبقى الهوية). في المجموعة الفرعية 1448:
    stale-بدل-no-such ‏2 ← 0 (`test_no_top_browsing_context` في click وget_text نجحا).
    بنية إطار مغلق أُضيفت (علم لكل نافذة + حظر أوامر السياق الحالي بـ`no such window` مع
    إبقاء أوامر top-level + مسبار إعادة تشغيل مسار الإطار والتحقق من isConnected/frame-id
    بعد أوامر قد تزيل الإطار)، لكنها لا تُفعَّل في fixture WPT بدليل مقاس: المحرك يعامل
    `parent` كـcross-origin دائمًا (`parent.remove()` يرمي SecurityError) فإزالة الإطار لا
    تحدث أصلًا في DOM المحرك (isConnected يبقى true وfind للإطار ينجح بعد النقر) — السبب
    الجذري سطح أصل/إطارات في المحرك (A5/vendor)، لا main.rs. المتبقي في المجموعة:
    `no such element/shadow root` بدل `no such window` ‏8 (كلها closed_frame).
- [x] A4 `assert 500 == 400` (~106) — invalid argument بدل unknown error.
  - تقدم مقاس (نفس المجموعة الفرعية): فصل تحقق شكل القدرات (400 invalid argument) عن المطابقة
    (500 session not created) في main.rs. في المجموعة الفرعية: `500==400` ‏106 ← 0،
    و`200==400` ‏555 ← 25 (أغلبها تفاعلية عناصر/محرك A5). القلب بانتظار F2.
  - عدم انحدار: round4 ‏80/80 على نفس الثنائي؛ selenium_remote ‏39/41 (الفشلان حوارات
    unexpected-alert من عمل A2 المتزامن في نفس الثنائي، لا تحقق الوسائط).
  - عدم انحدار العامل اللاحق على render ‏60ef79c0…: round4 ‏80/80 وselenium_remote ‏41/41
    (selenium 4.55.0 عبر uv cache؛ الفشلان السابقان زالا مع إصلاحات A2).
- [ ] A5 بقية أسباب classic بعد A1-A4 (تُصنف من analysis.txt وتُهاجم بالحجم).

### B. عناقيد WPT bidi
- [ ] B1 غياب InvalidArgumentException عند مدخلات غير صالحة (~1225).
  - تقدم مقاس (2026-12-27، bidi.rs فقط): `validate_params` شامل قبل أي
    unsupported/فحص وجود (أنواع/نطاقات/enum/URL/proxy/headers/urlPatterns/
    local values/target/media/geolocation/locale/timezone/أسماء أحداث
    الاشتراك)، و`convert_actions` صارم كامل (أكبر عنقود 287)، ونطاقات
    contexts/userContexts لكل اشتراك مع أخطاء `no such frame`/
    `no such user context` الصحيحة. مجموعة ممثلة 51 ملفًا (invalid لكل
    وحدة + ملفات أحداث/حالة): قبل 708/2586 ← بعد 2417/2586، ثم +6 في
    إعادة تشغيل 5 ملفات أحداث بعد إصلاح hasPlannedNavigation/handler
    (15 ← 21 من 98). أمثلة: perform_actions/invalid ‏116/403 ← 403/403،
    set_extra_headers ‏1/88 ← 87/88، create_user_context ‏3/134 ← 134/134،
    print ‏23/83 ← 83/83، get_cookies/invalid ‏0/87 ← 86/87.
    القلب بانتظار F2 (إعادة WPT كاملة؛ الخام قبل الجولة bidi ‏1375/7000).
- [ ] B2 مهلات أحداث BiDi (~903).
  - تقدم مقاس: اشتراكات بنطاق دقيق لكل اشتراك (contexts/userContexts/
    global) ومطابقة حدث بالنطاق، تصريف الأحداث ورسائل القنوات قبل رد
    الأمر المنتج لها (خيوط حاجبة وinline، بقفل تصريف يمنع التكرار)،
    poll ‏150ms ← 50ms، إثراء أشكال الأحداث (children:null +
    hasPlannedNavigation + userContext في contextCreated، حذف
    sandbox:null ومعرّف realm بالجيل المتسق مع getRealms/نتائج التقييم،
    handler/defaultValue في userPromptOpened، مستويات log وأساليب
    console.assert/table/timeEnd ونص null/undefined حرفيًا، إكمال
    كوكيز أحداث الشبكة). في المجموعة: console ‏9/19 ← 18/19،
    fragment_navigated ‏13/22 ← 14/22؛ الباقي الأكبر مسمى خارج bidi.rs:
    سياقات iframe الفرعية غير موجودة في الدرايفر (context_created
    ‏3/39، realm_created ‏3/26، navigation_failed ‏1/12 أغلبها
    timeouts ‏CSP/beforeunload/إطارات)، وتوليد أحداث الشبكة/الاعتراض
    في main/engine. القلب بانتظار F2.
- [ ] B3 `assert False` (~332) — تصنيف ثم إصلاح بالحجم.
  - التصنيف من الخام: partitionKey:null ‏238، sandbox:null/handler
    ‏77، أبعاد clientWindow عشرية ‏67، media features لا تُطبق ‏40،
    locateNodes يعيد [] ‏4. الإصلاحات في bidi.rs: partitionKey dict
    (مع C1)، حذف sandbox:null + handler، أبعاد صحيحة + نموذج حالة
    نافذة headless حقيقي (maximized/fullscreen يغيّر viewport فعليًا،
    normal يستعيد rect؛ state ‏0/19 ← 19/19 وrect_state ‏0/16 ←
    16/16)، media features dict ← قائمة المحرك مع unsupported صريح
    لغير prefers-color-scheme/reduced-motion (features ‏0/29 ← 2/29،
    الباقي 27 unsupported مسمى بسطح محرك غير موجود)، attributes/
    nodeValue دائمًا في عقد serializer، فلتر كوكيز كامل
    (value/size/expiry؛ get filter ‏0/22 ← 20/22)، networkConditions
    ‏{type:"offline"} كان يُقرأ كـbool فلا يعمل أبدًا. القلب بانتظار F2.
  - عدم انحدار على نفس الثنائي: round5_b ‏67/67؛ round7_bidi ‏50/51
    (الفشل الوحيد فحص «jpeg unsupported» القديم بعد تنفيذ C1 للـjpeg).
- [x] B4 SyntaxError في سكربتات الاختبار المرسلة للمحرك (~407) — التصنيف (484 في الخام): السبب الجذري ليس فجوة لغة JS في bootstrap، بل الدرايفر كان يضمّن تعبير script.evaluate بين قوسين فتنكسر السكربتات الكاملة (`const controller…` ‏180، `throw` ‏70، `;` ‏~140، `const` ‏32). الإصلاح: تقييم عبر `(0,eval)` فيعيد قيمة الإكمال، وcallFunction/preload يحلّلان التصريح عبر eval داخل try. لا تعديل vendor/bootstrap (لا فجوة لغة مثبتة). تحقق: tests/round100_c1_test.py ‏47/47 على release-dist؛ أثر WPT يُقاس في F2.
- [ ] B5 بقية أسباب bidi بعد B1-B4.

### C. BiDi unsupported المعلنة (docs/round5-b.md)
- [x] C1 كل بند unsupported: نُفّذ ما أمكن على سطح المحرك وبقي الباقي ⛔ بسبب مسمى ودليل في جدول الاستبعاد أدناه — لا صمت.
  المنفذ (tests/round100_c1_test.py ‏47/47): jpeg screenshot/screencast + quality + ملف Motion-JPEG AVI وpath، storage partitions (context/storageKey userContext/sourceOrigin + partitionKey حقيقي)، emulation طبقي (user-agent سلكيًا وnavigator، client-hints ‏userAgentData + Sec-CH-UA*، screen settings، geolocation error code 2)، permissions بحسب origin/userContext.
  المستبعد بدليل: bluetooth ‏289، per-context prompt ‏88، sandbox ‏53+8، scrollbar ‏53، scripting ‏45، viewport-meta ‏41، text-layout ‏41، forced-colors، DPR ‏8، shadow-all ‏12، context locator ‏12، promptUnload، webExtension ‏46، speculation ‏5، cdp ‏0، screencast video/*.

### D. FedCM
- [x] D1 FedCM: غير قابل للتنفيذ الفعلي على المحرك — موثق بدليل في جدول الاستبعاد (لا IdentityCredential مقاسًا، تدفق IdP بfetch داخلي وموافقة مستخدم غير موجودين)؛ الأوامر الثمانية unsupported صريحة، و`credentials.get({identity})` أصبح يرفض NotSupportedError بدل حلّ null صامتًا.

### E. أمثلة اللغات
- [x] E1 مثال C#: ثُبّت .NET SDK 8.0.134، `dotnet run` استعاد Selenium.WebDriver من NuGet وترجم بنجاح، لكن سياسة sandbox (`other_tcp`=Deny) تعترض TCP المباشر من عملية dotnet حتى إلى 127.0.0.1/localhost (بإلغاء بروكسي البيئة أيضًا) فلا تصل الجلسة للدرايفر — نفس اعتراض Java. موثق في examples/README.md.
- [x] E2 مثال Ruby: شُغّل فعليًا (Ruby 3.2.3 + selenium-webdriver 4.44.0 ضد الدرايفر + testserver): exit 0، `title: RAPIDON Test Index` و`heading: RAPIDON Test Server`. موثق في examples/README.md.

### F. عدم الانحدار وإعادة القياس
- [x] F1 كل حزم المشروع لا تنقص عن خط الأساس أعلاه — أُعيد تشغيلها كلها
  2026-12-27 على الثنائيين النهائيين (render `b169a402…`، norender
  `f40ae674…`): round4 ‏80/80، round5_b ‏67/67، round5_f ‏92/92 (render؛
  norender ‏90/90 لفحصين render-only)، round5_h ‏59/59، round5_k ‏50/50
  (render)، round6_b ‏32/32، selenium_remote ‏41/41، SDK ‏120 اختبارًا
  OK (skipped=1 على render)، XPath ‏93/93، parity ‏86/86 و22/22 و58/58،
  round100_c1 ‏47/47، round7_bidi ‏51/51 (بعد تحديث توقع jpeg القديم:
  كان يرسل `{"type":"jpeg"}` ويتوقع unsupported؛ أصبح يرسل الشكل
  المواصفاتي `image/jpeg` ويتحقق من بايتات JPEG حقيقية — توثيق في
  الاختبار نفسه)، crash suites: js-hostile وrecovery وstress
  (10,000 عملية + 1,000 جلسة) وFFI ‏17/17 — كلها ALL PASS.
- [x] F2 إعادة تشغيل WPT كاملة على الثنائي النهائي ونشر الخام في docs/WPT.md
  — classic ‏3289/3954=83.18%، bidi ‏3693/7171=51.50%، interop ‏9/27،
  المجموع ‏6991/11152=62.69% (الخام في docs/wpt-raw-2026-12-27-100/).
- [x] F3 الحجوم قبل/بعد مسجلة — norender: ‏60,378,192 ← 60,652,624
  (+274,432)، xz: ‏15,454,444 ← 15,549,476 (+95,032)، SHA-256
  `f40ae674e9c672c8572c32dd2d9846dca7701e349cbc3aa874ad81e7bc3f54ef`.
  render: ‏80,047,192 ← 80,313,432 (+266,240)، xz: ‏28,146,860 ←
  28,239,556 (+92,696)، SHA-256
  `b169a402409ad8d629dd00ccbc06d8c4dd5fe8f7c3ed8e76a0e8e0cb5cffc23c`.

## تصنيف الاستبعاد (يُملأ أثناء الجولة، بندًا بندًا)
كل بند ⛔ يكتب هنا: البند، العدد في WPT، السبب (سطح محرك غير موجود /
غير منطبق على headless بلا واجهة / يتطلب عتادًا أو خدمة خارجية)، والدليل.

| البند | العدد | السبب | الدليل |
|---|---:|---|---|
| bluetooth.* (simulateAdapter/PreconnectedPeripheral/Service/Characteristic/Descriptor/GattConnectionResponse/GattDisconnection/disableSimulation/handleRequestDevicePrompt + أحداث prompt/GATT) | 289 اختبارًا، كلها unsupported في الخام (221+41+16+11 رسالة) | **خارج النطاق نهائيًا بقرار المستخدم** (2026-12-27: «اذا بتسبب بمتاعب مالك من عاره البلوتوث هذا») — لا يُبنى أي سطح Bluetooth ولا يدخل في مقام الـ100%. يؤيده تقنيًا: لا Web Bluetooth في المحرك أصلًا والمحاكاة تتطلب مكدسًا كاملًا | فحص فعلي على الدرايفر: `typeof navigator.bluetooth === "undefined"`؛ بحث vendor/engine بلا أي سطح Bluetooth؛ التحقق من المدخلات غير الصالحة يسبق unsupported (B1) |
| per-context unhandledPromptBehavior (browser.createUserContext) | 88 (64 invalid + 23 وظيفية + 1) | معمارية حوارات مشتركة: DialogHandle واحد للجلسة كلها (SharedSession.dialogs) وأوامر alert وتسجيل أحداث userPromptOpened/Closed خارج خيط الجلسة مبنية عليه؛ الفصل لكل user-context يتطلب حالة حوار لكل Browser + تبديل المقبض المشترك + حقل handler في الحدث، وهو يتصادم مع إعادة تصميم الحوارات الجارية (A2) في هذه الجولة | `Op::BiDiCreateUserContext` يرفض صراحة «dialogs are shared across the session»؛ `Browser::new_user_context` ينسخ نفس `dialogs` handle؛ التحقق من القيم غير الصالحة مغطى بـB1 |
| sandbox realms / preload sandbox | 53+8 | سطح محرك غير موجود: realm واحد لكل سياق، لا isolated worlds؛ عزل بـProxy/with تقريب يكسر هوية الكائنات ودلالة realm | رفض صريح في bidi.rs؛ لا سجل realms في vendor |
| emulation.setScrollbarTypeOverride | 53 | لا سطح تبديل نوع scrollbar مكشوف للدرايفر؛ العرض الافتراضي المقاس 0 (overlay-like) وclassic يتطلب حجز layout في vendor | قياس فعلي: عرض scrollbar للصفحة والعنصر 0؛ `CLASSIC_SCROLLBAR_GUTTER=15` في obscura-render مرتبط بـCSS لا بسطح override |
| emulation.setScriptingEnabled | 45 | لا مفتاح scripting على مستوى الصفحة/السياق مكشوف؛ `scripting_enabled` في vendor لحالات frame/sandbox iframe فقط | قياس: `noscript.childElementCount===0` (دلالة scripting مفعّل دائمًا) |
| emulation.setViewportMetaOverride | 41 | لا سطح viewport-meta؛ vendor يقيّم metadata فقط لوضع mobile/wide-document عند التحميل | قياس: `<meta viewport width=345>` يُتجاهل، clientWidth=1280 |
| emulation.setTextLayoutModeOverride | 41 | لا text-size-adjust/autosizing في vendor | بحث سلبي في vendor؛ قيمة `-webkit-text-size-adjust` فارغة مقاسة |
| emulation.setForcedColorsModeThemeOverride | — | لا سطح override؛ إشارة تقييم media في css.rs فقط | قياس: `matchMedia('(forced-colors: active)').matches === false` دائمًا |
| setViewport DPR != 1 | 8 | DPR ثابت 1 في layout/raster، لا سطح مقياس | رفض صريح مسمى في bidi.rs |
| includeShadowTree "all" | 12 | لا سجل closed shadow roots في المحرك | رفض صريح؛ "open" منفذة منذ round7 |
| locateNodes context locator | 12 | لا child-frame browsing contexts في الدرايفر | رفض صريح مسمى |
| browsingContext.close promptUnload | منفذ (A2، 2026-12-27) | beforeunload حقيقي في vendor gate + handler جلسة BiDi (accept/dismiss/ignore) + أحداث userPromptOpened/Closed بسياق المالك | WPT: navigate_beforeunload+prompt_unload ‏24/24؛ مجموعة handle_user_prompt/user_prompt_opened/user_prompt_closed/prompt_unload/navigate_beforeunload ‏69 ناجحة + خطأ teardown واحد (handler test_ignore) على render ‏`3ed26c93…` |
| webExtension.install/uninstall | 46 unsupported من 52 | لا سطح تثبيت/تشغيل إضافات في المحرك | رفض صريح بعد تحقق B1 من شكل extensionData |
| speculation.* | 5 اختبارات، 0 unsupported في الخام | لا سطح prerender/prefetch | لا تظهر كـunsupported؛ تُوثق كما هي بعد إعادة قياس F2 |
| cdp.* (وحدة BiDi) | 0 اختبار WPT | لا جسر من اتصال BiDi إلى آلية CDP (CDP يعمل على endpoint خاص به) | رفض صريح مسمى غياب الجسر |
| screencast video/* (webm/mp4) | — | لا مرمّز حاوية فيديو؛ التسجيل Motion-JPEG AVI حقيقي + إطارات png/jpeg، ولا يُلصق AVI كـWebM | رفض صريح يسمي الحاوية؛ اختبارات تشغيل الملف داخل `<video>` قد تفشل (فك AVI/MJPEG في vendor غير مثبت) |
| FedCM (D1) | 0 اختبار WPT | سطح محرك غير موجود: لا IdentityCredential في vendor/engine إطلاقًا؛ التدفق يتطلب جلب config/accounts/assertion من IdP بfetch داخلي (Sec-Fetch-Dest: webidentity + كوكيز جلسة IdP + موافقة مستخدم) لا يملكه المحرك، وpolyfill بلا ذلك يزيّف حوار هوية | قياس فعلي: `typeof IdentityCredential === "undefined"`؛ `navigator.credentials.get({identity})` كان يحلّ null صامتًا فأصبح يرفض NotSupportedError صراحة؛ الأوامر الثمانية 500 unsupported operation مسماة + اختبار رجوع `python/tests/test_fedcm_unsupported.py` |

## النتيجة النهائية (تُملأ بقلب البنود لا بتحرير العنوان)
- WPT classic: قبل 1331/3973=33.50% ← بعد **3289/3954=83.18%** (665 فشل، 0 خطأ).
- WPT bidi: قبل 1375/7000=19.64% ← بعد **3693/7171=51.50%** (2600 فشل، 878 خطأ).
- WPT interop: قبل 9/27 ← بعد **9/27**. المجموع: 2715/11000=24.68% ←
  **6991/11152=62.69%**. المقامات تختلف قليلًا بين التشغيلين بسبب حالات
  setup/teardown الإضافية في JUnit (موثق في docs/WPT.md).
- **ليست 100% حرفيًا.** البنود المغلقة بدليل: A4، B4، C1، D1، E1، E2،
  F1، F2، F3، G1-G5 = **14/22 بندًا**. البنود غير المغلقة مسماة أدناه
  بأرقامها المتبقية في الخام النهائي؛ تقدمها مقاس لكنها لم تصل صفرًا.
- الباقي غير المنجز بندًا بندًا:
  - A1: `assert 200 == 400` ‏616 ← **55** متبقيًا في classic.
  - A2: عنقود الحوارات ~969 ← alert/user_prompts ‏952/976 وأخطاء classic
    **0**؛ المتبقي 24 فشلًا (منها مؤقّت صفحة أثناء خمول، حدود محرك معلنة
    في بند A2 أعلاه).
  - A3: أسماء أخطاء no-such/stale ‏~142 ← **64** في classic (منها إطار
    مغلق ← `no such window` يحتاج سطح أصل/إطارات في المحرك).
  - A5: بقية classic ‏665 فشلًا موزعة: `assert False` ‏75،
    `200 == 500` ‏39، مهلات 32، ظل مغلق/عناصر/نوافذ/طباعة pageRanges/
    مفاتيح خاصة/cookies — التفصيل في analysis.txt الخام.
  - B1: غياب InvalidArgumentException ‏~1225 ← رسائل
    InvalidArgumentException المتبقية في bidi ‏807 (تشمل أخطاء teardown
    متكررة في network و«no such …» لسياقات iframe غير موجودة).
  - B2: مهلات أحداث BiDi ‏~903 ← **492** (Future did not resolve ‏386)؛
    أكبر سبب: سياقات iframe الفرعية غير موجودة في الدرايفر وأحداث شبكة
    ناقصة (`isBlocked` ‏113).
  - B3: `assert False` في bidi ‏~332 ← **217**؛ مفاتيح ناقصة في أشكال
    الأحداث/النتائج 194.
  - B5: بقية bidi: network ‏430/1640، script ‏626/1325،
    browsing_context ‏699/1315، interop ‏9/27 (مراجع مشتركة classic↔BiDi).
  - المستبعد ⛔ بدليل في جدول الاستبعاد أعلاه يبقى كما هو، وفي مقدمته
    **Bluetooth خارج النطاق نهائيًا بقرار المستخدم** (254 في الخام
    النهائي)، وper-context prompt ‏24، وsandbox ‏48.

## نتيجة البنود الثمانية النهائية (2026-12-27، بعد الموجتين)

أمر المستخدم بإكمال البنود الثمانية المفتوحة (A1، A2، A3، A5، B1، B2،
B3، B5) كلها بدون استثناء، ولا تجميع معماريات ولا رفع حتى يقول هو.
نُفّذت موجتان (iframe child contexts؛ classic A1+A3+A5 ‏+364 subset؛
BiDi B1+B3 ‏+740؛ A2 حوارات/beforeunload/idle pump؛ B2+B5 أحداث/شبكة
+119 subset مع إصلاح التعليق التراكمي وprovideResponse) ثم أُعيد البناء
والقياس الكامل على الثنائيين النهائيين:

- الحجوم: norender ‏60,652,624 ← **60,996,688** (+344,064)، xz
  ‏15,549,476 ← **15,660,152** (+110,676)، SHA-256
  `7add63bd96cbc4368eaba9784598380c73781c7bba5d194a47f3d2a02b4e0d85`.
  render ‏80,313,432 ← **80,673,880** (+360,448)، xz ‏28,239,556 ←
  **28,353,280** (+113,724)، SHA-256
  `6bd4abc5396a0448686e0c94a34a4fb5e56d7b748db6d4a8103b90e6765e3605`.
- WPT كاملة على render النهائي (الخام `docs/wpt-raw-2026-12-27-final8/`):
  classic ‏3289/3954=83.18% ← **3815/3954=96.48%** (139 فشل، 0 خطأ)،
  bidi ‏3693/7171=51.50% ← **5270/6946=75.87%** (1460 فشل، 216 خطأ)،
  interop ‏9/27 ← **21/28**، المجموع **9106/10928=83.33%**.
  **ليست 100% حرفيًا** في أي محور، ولا بند من الثمانية وصل صفرًا
  مطلقًا؛ كلها بقيت مفتوحة [ ] أعلاه بأرقامها المتبقية الفعلية:
  - A1: ‏`200==400` ‏55 ← **1** (`test_desired`؛ `desiredCapabilities`
    مقبول عمدًا لتوافق Selenium 3، موثق) و`500==400` ‏0.
  - A2: alert/user_prompts ‏952/976 ← **970/976**؛ الباقي 6 كلها
    get_all_cookies domain (حدّ harness ‏127.0.0.1 مقابل
    web-platform.test)، لا حوارات؛ أخطاء classic ‏0.
  - A3: أسماء أخطاء خاطئة ‏64 ← **0** mismatch؛ ذكر no-such/stale
    المتبقي 5 لأسباب أخرى مسماة في الخام.
  - A5: بقية classic **139** (script timeout ‏11 print/pdf.js،
    cookies ‏7، `window.render` ‏6، perform_actions ‏40/747،
    print ‏17/54، take_element_screenshot ‏11/40 — التفصيل analysis.txt).
  - B1: رسائل InvalidArgumentException ‏807 ← **41**.
  - B2: مهلات أحداث ‏492 ← **284** (Future did not resolve ‏201).
  - B3: ‏`assert False` ‏217 ← **72**.
  - B5: بقية bidi **1676** غير ناجح: bluetooth ‏254 (خارج النطاق
    بقرار المستخدم)، unsupported بأسطح محرك غير موجودة (sandbox،
    per-context prompt ‏24، scrollbar، scripting، text-layout،
    viewport-meta، DPR)، network ‏306 فشل/1441، script ‏279/1325،
    browsing_context ‏277/1289، emulation ‏285/827.
- عدم الانحدار على الثنائيين النهائيين (render/norender): round4
  ‏80/80 و80/80، 5b ‏67/67 و**63/67** (حوارات norender في سياق
  الحزمة؛ النقر المعزول يعمل — فجوة variant مسماة أدناه)، 5f ‏92/92
  و90/90، 5h ‏59/59 و59/59، 5k ‏50/50 و49/49، 6b ‏32/32 و32/32،
  selenium_remote ‏**40/41** render (جذر مغلق أدناه) و38/41 norender
  (screenshot/print render-only + الجذر المغلق)، SDK ‏120 اختبارًا:
  render ‏119 ناجحًا +1 خطأ (الجذر المغلق) +1 skipped، norender
  ‏118 +1 فشل (نقر ظل) +1 خطأ (screenshot render-only) +1 skipped،
  XPath ‏93/93 و93/93، parity ‏86/86 و22/22 و58/58 على كليهما،
  round100_c1 ‏47/47 render (norender يتوقف عند screenshot
  unsupported المعلن)، round7_bidi ‏51/51 render (norender كذلك)،
  crash: js-hostile وrecovery وstress ALL PASS على norender وjs/stress
  على render (recovery مصممة على variant norender وترفض مسار render
  صراحة)، FFI ‏17/17 ASan+UBSan.
- توقعات قديمة حُدّثت بفحوص أقوى للقيمة الفعلية مع توثيق داخل
  الاختبار: round7_bidi (includeShadowTree none/all، context locator،
  promptUnload — كلها منفذة الآن)، round5_h (تنقل SW cache يُسجَّل
  بلا دليل شبكة)، SDK وselenium_remote (جذر مغلق: مرجع يرجع والبحث
  داخله متوقع — وهذا الفحص يكشف البق التالي ولا يخفيه).
- بقان مسميان لم يُصلحا في هذه الجولة: (1) أطفال الجذر المغلق
  المنشأة أثناء تحميل الصفحة تضيع (`innerHTML` فارغ؛ الإنشاء
  الديناميكي يعمل) — يكسر SDK ‏1 وselenium_remote ‏1 على render؛
  (2) نقر عنصر داخل ظل في norender يرجع 200 ولا يطلق المعالج
  (hit-test بلا layout ظل) وحوارات 5b في norender ‏63/67.
- لا تجميع معماريات ولا رفع ولا نشر في هذه الجولة، بأمر المستخدم.
  Bluetooth خارج النطاق بقراره.

### G. Zero Process Crash (مسار موازٍ بأمر المستخدم 2026-12-27)
- [x] G1 Crash Audit (Python/C++/Rust/JNI/FFI/C ABI) في docs/CRASH_AUDIT.md
  — لا سطح JNI في الشجرة أصلًا (موثق).
- [x] G2 Memory/Exception/Thread Safety وإصلاحاتها — إصلاحات FFI/C++/PyO3/
  HTTP/watchdog السكربتات/SDK موثقة في CRASH_AUDIT §2-3.
- [x] G3 Browser Lifecycle + Crash Recovery — مقاس بقتل الدرايفر فعليًا
  (SIGKILL/SIGABRT، أخطاء مكتوبة، لا zombies)؛ worker-per-session قُيّم
  بقياس (+25MiB RSS/جلسة، +20ms بدء) وقُرر عدم بنائه داخل الدرايفر هذه
  الجولة بأسباب موثقة (CRASH_AUDIT §7) — العزل موجود أصلًا لكل كائن
  درايفر في بايثون. الحد المتبقي مسمى: جلسات Remote مشتركة تتشارك مصير
  abort قاتل في V8.
- [x] G4 Stress موثق بالأعداد الفعلية (10,000 عملية و1,000 جلسة، أُعيد
  تشغيله في F1: ALL PASS) + Sanitizers حيثما أمكن (ASan/UBSan لجانب C؛
  Rust sanitizers غير متاحة بلا nightly — مصرح به، لا مدعى).
- [x] G5 صفر انهيارات غير متوقعة في الاختبارات الموثقة — لا ادعاء مطلق
  (المخاطر المتبقية مسماة في CRASH_AUDIT §8).
