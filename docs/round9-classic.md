# RAPIDON جولة 9 — إغلاق Classic (الـ139)

الخام: `docs/wpt-raw-2026-12-27-final8/` — Classic ‏3815/3954 = 96.48%،
139 فشلًا، 0 خطأ. ثنائي خط الأساس (render):
`target/wpt/rapidon-driver-under-test`، 80,673,880 بايت،
SHA-256 ‏`6bd4abc5396a0448686e0c94a34a4fb5e56d7b748db6d4a8103b90e6765e3605`.

لا تجميع ولا Release ولا رفع في هذه الجولة. Bluetooth خارج النطاق.
عاملان متوازيان في نفس الشجرة: BiDi timeouts
(`docs/round9-bidi-timeouts.md`، يلمس `bidi.rs` والمحرك) وانحدارات
selenium_remote/حوارات norender (`tests/regression_shadow_dialog_test.py`،
يلمس `main.rs` والمحرك وvendor). التداخلات موثقة في آخر الوثيقة.

## تصنيف الـ139 بحسب المنطقة والسبب الجذري

| المنطقة | العدد | السبب الجذري |
|---|---:|---|
| perform_actions | 40 | انظر التفصيل أدناه |
| release_actions | 4 | keyup بترتيب الإدخال لا العكس (2)، dblclick تجريبي زائد (2) |
| print | 17 | harness لا يخدم `/print_pdf_runner.html` وpdf.js (11 مهلة + 6 `window.render is not a function`) |
| screenshots | 13 | مقارنة بكسل دقيقة داخل iframe/zoom/scroll (8)، اسم خطأ صفر الأبعاد (3)، عنصر 32768px يتجاوز حد التخصيص (1)، scroll-into-view بكسل (1) |
| cookies | 7 | نطاق الكوكي `127.0.0.1` مقابل توقع `web-platform.test` — قيد harness |
| session/status | 10 | beforeunload object-form ‏5، وتفرّعات مقصودة/قابلة للإصلاح 5 |
| execute sync/async | 10 | مرجع إطار cross-origin ‏2، `document.all` ‏2، حذف `JSON.stringify` ‏2، نوافذ/builtins تجريبية 4 |
| find/tag/shadow | 9 | XPath `name()` في XHTML ‏4، implicit wait ‏null في shadow ‏2، CSS namespace ‏1، builtins معدّلة 2 |
| frames | 7 | مضيف `www.` في harness ‏2، نوع معرّف الإطار 1، إطار قيد التحميل/frameset ‏3، clone إلى iframe ‏1 |
| element click/send keys | 8 | روابط target من إطار متداخل 3، خيار select ‏2، caret ‏contenteditable ‏1، إغلاق/حالة إدخال 2 |
| new window/history/navigation | 13 | history.length ‏2، تحديد contenteditable ‏2، state/activation ‏2، iframe history ‏6، file protocol ‏1 |
| get_current_url/file | 1 | `KeyError: 'doc_root'` في harness |
| **المجموع** | **139** | |

### perform_actions ‏40 بالتفصيل

- مدة بلا استيفاء (mouse/touch/wheel حدث واحد): 3
- عنصر في إطار ممرَّر يُمرَّر قسرًا (500→440): 4
- إغلاق سياق التصفح أثناء الأكشنز لا يرفع NoSuchWindow: 4
- اختصارات لوحة مفاتيح (Ctrl+A ثم ArrowRight ينهار خطأ): 1
- مفاتيح grapheme مرفوضة (تاميل/هانغول/تايلاندي/إيموجي ZWJ): 4
- wheel وpointermove بالمدة لا يتزاوجان: 1
- dblclick: يطلق بعد تحرك 10px ‏(1)، ويضيع بعد pause ‏650ms ‏(1)
- حركة أولى إلى (0,0) تطلق mousemove: 1
- سحب وإفلات: `dragenter` بدل `dragover` في الموضع 2: ‏3
- pointer_origin: خارج الحدود لا يرفع (1)، مركز مرئي جزئيًا (1)،
  أكبر من viewport ‏(1)، inline-block بلا rect ‏(1)
- خصائص pen: ‏8 أحداث بدل 10: ‏1
- خصائص touch: ‏6 بدل 7: ‏3
- رفع إصبعين في tick واحد: `Touch already active`: ‏1
- triple-click لا يختار نص الفقرة: 1
- wheel بلا `scrollend`: ‏1
- wheel داخل iframe ‏(src ديناميكي): 6

## تفرّعات مقصودة لا تُ «تصلَح»

- `desiredCapabilities` مقبول عمدًا لتوافق Selenium 3 (فشل WPT واحد).
- معرّف إطار نصي (name/id) مقبول لتوافق Python SDK (فشل واحد).
- جلسات متعددة: `test_repeat_new_session` و`status.ready` يعكسان
  قدرة حقيقية (حتى 64 جلسة)؛ تغييرهما يكسر Selenium Remote.

## قيود harness (ليست عيوب درايفر، ولا تُزوَّر)

- print/pdf.js ‏17: harness لا يسجّل مسارات pdf.js الرسمية.
- cookies ‏7: عناوين الاختبار `127.0.0.1` والتوقع `web-platform.test`.
- مضيف `www.127.0.0.2`: ‏2.
- file protocol ‏2: غياب `doc_root` من إعداد harness.

## الإصلاحات

`crates/rapidon-engine/src/lib.rs`:

- استيفاء مدة pointerMove/touchMove/wheel إلى أحداث متزايدة،
  وتزاوج wheel+move في نفس tick، ونسخ مدة wheel وانتظارها.
- مركز العنصر المرئي المقصوص دون تمرير قسري لعنصر ظاهر
  (إطارات ممرَّرة، ظاهر جزئيًا، أكبر من viewport).
- dblclick/triple-click: سلسلة detail بموضع ووقت pointerdown،
  واختيار نص الفقرة عند triple-click.
- release: keyup بالعكس، تصفير حالة المؤشر وسلسلة النقر.
- حركة أولى إلى (0,0) بلا حدث؛ pen يفقد hover عند الضغط
  فيعيد pointerover/enter؛ خصائص مؤشر لكل أكشن لا متراكمة.
- لمس: تجميع نفس tick بلقطات نقاط، pointerup بعد حركة،
  و`changedTouches` جماعي في vendor bootstrap.
- `scrollend` بعد تمرير wheel.
- ArrowLeft/Right ينهار إلى حافة التحديد؛ مفاتيح grapheme
  متعددة النقاط مقبولة في المحرك.
- إغلاق سياق أثناء perform_actions يرفع `no such window`.
- لقطة عنصر: خطأ `unable to capture screen` وقصّ العنصر
  الضخم إلى تقاطع viewport.
- selectedness ضمني لأول خيار غير معطّل في single-select.
- `isContentEditable` و`document.all` في preload؛ focus
  contenteditable يضع التحديد في البداية مع selectionchange،
  وsend-keys لغير المركّز يلحق في النهاية.
- `history.state` يبقى عبر refresh؛ `navigation.activation`
  ‏(push/replace/reload/traverse).
- joint history بهوية مسار بنيوي لا context_id.

`crates/rapidon-webdriver/src/main.rs`:

- proxy افتراضي `{}` و`direct` عند الطلب الصريح فقط.
- مطابقة platformName حساسة لحالة الأحرف.
- علامتا grapheme تايلاندي/لاو U+0E33/U+0EB3.
- implicit wait ‏null بلا مهلة.
- تسلسل `document.all`؛ وسيط إطار cross-origin يمر دون
  SecurityError.
- نافذة WebDriver قابلة للإغلاق بالسكربت.
- ربط خطأ `unable to capture screen`.

`vendor/obscura/crates/obscura-js/js/bootstrap.js` (تداخل موثق):
`changedTouches`/`touches` جماعية لحدث لمس واحد اللحظة.

اختبار انحدار: `tests/round9_classic_test.py` — على ثنائي
final8 ‏2/16، وعلى ثنائي الجولة 16/16.

## القياس قبل/بعد

مجموعة فرعية Classic من 37 ملفًا تغطي العناقيد المعدّلة
(perform/release actions، لقطة عنصر، جلسة، execute، shadow
find، select، contenteditable، new window، back/forward/
refresh، navigate، status)، بنفس harness والمنافذ:

| | ناجح | فاشل | المجموع |
|---|---:|---:|---:|
| قبل (final8 raw، نفس الملفات) | 433 | 72 | 505 |
| بعد (ثنائي الجولة) | 477 | 28 | 505 |

ثنائي بعد: `target/round9-classic/release/rapidon-driver`،
124,800,608 بايت، SHA-256
‏`e215c2fc5c585d2e014343ff15576404954d9ae214c2f1d2e3ac3cb2edd7c566`.
هذا قياس مجموعة فرعية، لا ادعاء نسبة Classic كاملة؛ لم يُعاد
تشغيل الـ3954 كاملة في هذه الجولة.

## ما بقي في المجموعة الفرعية (28) بندًا بندًا

- touch duration حدث واحد: 1 (قمع حركة tap في vendor).
- draggable: `dragenter` قبل `dragover`: ‏3.
- inline-block بلا rect في مساعد WPT: ‏1.
- خصائص touch: ترتيب pointerup/out: ‏3.
- wheel داخل iframe بـsrc ديناميكي لا يحمّل/يمرّر: 6.
- dblclick تجريبي دون release: ‏1.
- تفرّعات مقصودة: repeat session ‏1، desiredCapabilities ‏1،
  status ready ‏1.
- مرجع إطار execute: يمر الآن لكن المساواة false: ‏2.
- أول تنقل لا يستبدل about:blank ‏(history.length=2): ‏2
  (vendor history push).
- تحديد contenteditable الأولي في نافذة جديدة: 2.
- iframe مُدخل قبل المتنقَّل لا يحمّل عند back: ‏2.
- fragment في iframe لا يتقدم forward: ‏2.

## ما بقي خارج المجموعة الفرعية من الـ139

print/pdf.js ‏17 وcookies ‏7 ومضيف www ‏2 وfile ‏2 (قيود
harness أعلاه)، لقطات بكسل iframe/zoom ‏8، beforeunload ‏5،
XPath name() ‏4، frameset/تحميل إطار 3، روابط target متداخلة
3، وبقية بنود التصنيف التي لم تدخل المجموعة الفرعية ولم
تُصلَح في هذه الجولة. لا يُدّعى إغلاقها.

## تداخل العمال المتوازين

- عامل BiDi عدّل `bidi.rs` وvendor `ops.rs` (كسر التجميع
  مؤقتًا ثم أصلحه) و`docs/round9-bidi-timeouts.md`؛ إصلاح
  grapheme في المحرك يفيد BiDi input أيضًا.
- عامل selenium_remote/norender عدّل `main.rs` (منه
  `__driver_encode`/`__driver_restore_json` لbuiltins معدّلة)
  والمحرك وvendor واختباراته؛ تعديلاتي في `main.rs`/المحرك
  موضعية بمطابقة نص دقيقة.
- تعديلي الوحيد في vendor: `changedTouches` الجماعية في
  bootstrap.js.
