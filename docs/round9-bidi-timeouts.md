# RAPIDON جولة 9 — مهلات أحداث BiDi (تصنيف وإصلاح)

الخام: `docs/wpt-raw-2026-12-27-final8/` (bidi ‏5270/6946 = 75.87%).
الوثائق تقول «مهلات 284»؛ إعادة العدّ من XML بتعريف واسع (أي فشل/خطأ
رسالته فيها Timeout/timed out/Future did not resolve/Did not receive/
harness 90s) تعطي **288** سجلًا، منها سجلّا teardown مكرران لاختبارين
علّقا 90s وسجلّا `DID NOT RAISE TimeoutException` (توقّع مهلة لم تحدث).
التصنيف أدناه على الـ288 كلها حتى لا يختفي شيء.

## التصنيف بحسب الوحدة (من XML الخام)

| الوحدة | العدد |
|---|---:|
| network | 141 |
| browsing_context | 46 |
| script | 36 |
| log | 17 |
| emulation | 17 |
| input | 16 |
| integration | 8 |
| session | 7 |
| **المجموع** | **288** |

أشكال الرسائل: `Future did not resolve` ‏201، `Did not receive at
least N BiDi event(s)` ‏33، `Didn't receive expected events` ‏9،
harness ‏90s ‏9، انتظار حالة DOM/URL (traverse_history/scroll) ‏21،
`Didn't receive all events` ‏7، أخرى ‏8.

## التصنيف بحسب السبب الجذري (مقاس بمسبار على ثنائي final8)

1. **حدث لا يُولَّد أصلًا — تبادل شبكة فاشل لا يُسجَّل** (~64):
   `add_intercept/url_patterns` غير المطابق ‏24 + `fetch_error` ‏14 +
   أجزاء من before_request_sent/response_*/combined/auth.
   الدليل: مسبار fetch إلى `https://127.0.0.1:9/x` باشتراك شامل أعاد
   خطأ شبكة حقيقيًا و**صفر** أحداث؛ fetch ناجح لخادم محلي أعاد
   beforeRequestSent+responseCompleted بسياق صحيح. السبب: الالتقاط
   يسجّل عند `on_response` فقط؛ لا callback خطأ في vendor، فالطلب
   الفاشل (DNS/رفض اتصال/TLS) لا يترك تبادلًا، فلا beforeRequestSent
   ولا fetchError. الأنماط المطابقة تنجح لأن الحدث الموقوف يُولَّد من
   مسار الاعتراض لا من الالتقاط.
2. **حدث لا يُولَّد — لا تبادل شبكة أصلًا** (~35): data URL ‏8،
   كاش (cached_*/set_cache_behavior/cookies reload) ~20،
   serviceworker ‏3، redirect hop ثانٍ مفقود ~7. الصفحة تُخدَم من
   الكاش/data فلا يمرّ طلب بالشبكة، والحصاد من مخزن الالتقاط فقط.
3. **حدث يُفقد عند الاشتراك المتأخر/الأضيق (buffered events)** (~12):
   `session/subscribe` ‏7 + combined subscribe ‏3 + message
   subscribe. الدليل من نص الاختبارات: حدث وقع قبل الاشتراك أو خارج
   نطاقه يجب أن يُسلَّم عند توسيع الاشتراك؛ عندنا `push_events`
   يصرّف المؤشر ويرمي غير المطابق، وأول اشتراك يصفّر خط الأساس
   (baseline) فيرمي ما قبله.
4. **شكل قيمة يمنع الحدث — channel ليست دالة** (~17):
   `call_function/channel` ‏6 + `add_preload_script/arguments` ‏9 +
   message ‏2. الدليل بالمسبار: `TypeError: channel is not a
   function`؛ الاختبار يستدعي `channel({...})` والـreviver يعيد
   `{sendMessage}` فقط، فلا تُرسَل رسالة ولا يصل script.message.
5. **خطاف log يُثبَّت بعد سكربتات التحميل** (~14 من log ‏17):
   stacktrace ‏9 + text ‏5. الدليل بالمسبار: `console.log` أثناء
   تحميل المستند لا يصل، وبعد التحميل يصل؛ الحقن بعد `goto`.
   يرافقها: `args: []` دائمًا ولا stackTrace في أحداث console.
6. **realmDestroyed لا يُولَّد عند التنقل** (‏9): يُولَّد عند إغلاق
   السياق فقط؛ التنقل/إعادة التحميل يولّد realmCreated جديدًا بلا
   تدمير القديم. وجدنا أيضًا جيل realm لا يتقدم في أول تنقل بعد
   اشتراك synthetic (لا يُزرع الجيل 0).
7. **أحداث تنقل ناقصة** (~21): navigation_failed ‏12 (CSP/XFO/COEP
   في سياق علوي، مقاطعة بتنقل جديد، إغلاق سياق/إطار أثناء تنقل)،
   fragment_navigated لنفس الـfragment ‏4، navigation
   started/committed مقاطعة ‏8 (بعضها متداخل مع failed).
8. **حالة محرك لا حدث** (~51): traverse_history في إطار ‏14 (URL
   الإطار يعود about:blank)، locale في workers ‏14، input
   duration/wheel في إطار ‏10، geolocation watch ‏2،
   context_created target=_blank ‏2، download ‏2، وغيرها.
   الانتظار هنا على حالة DOM/URL لا على حدث BiDi.
9. **اعتراض/مصادقة/جامع بيانات** (~30): add_intercept
   contexts/phases ‏19 (حدث موقوف لا يصل لنطاق إطار/سياق آخر،
   window.open علّق 90s ‏2)، auth ‏8، data collector/disown ‏12
   (متداخلة العدّ مع 1/2 في بعضها).

الأعداد في 1-9 تقريبية بالعنقود الغالب لكل اختبار ومجموعها يتجاوز
288 قليلًا لتداخل سببين في اختبارات الشبكة؛ جدول الوحدات أعلاه هو
العدّ الدقيق.

## الإصلاحات في هذه الجولة

1. **تبادل شبكة فاشل يُسجَّل** (سبب 1): callback خطأ جديد في vendor
   (`ErrorCallback` في obscura-net client/lib، `Page::on_error` في
   obscura-browser وobscura facade) يُطلق من أخطاء validate/offline/
   transport/CORS/body في `client.rs` ومن غلاف `op_fetch_url` في
   obscura-js ops.rs (يشمل blocked/corsBlocked/abort). المحرك
   (`crates/rapidon-engine/src/lib.rs`) يسجّل تبادلًا حقيقيًا
   بـresponse=None وerror نصي، مع page_id لكل pending/exchange.
   حصاد الدرايفر (`main.rs` قسم BiDi) يزور **كل** مخازن الالتقاط
   (واحد لكل user-context profile، كان windows[0] فقط) وينسب الحدث
   لتبويب الصفحة المُصدِرة، ومعرّفات طلب فريدة عبر المخازن.
   preflight الـCORS وكل hop redirect صارا تبادلين مُشاهَدين
   (request/response/error) في ops.rs.
2. **Buffered events** (سبب 3، `bidi.rs`): أحداث لا يطابقها اشتراك
   حالي تُحتفظ (حتى 1000، الأقدم يُحذف) وتُسلَّم عند اشتراك لاحق
   مطابق، بترتيب buffered ثم synthetic ثم fresh، والإثراء مرة
   واحدة عند التصريف. لا baseline عند أول اشتراك؛ بدلًا منه baseline
   عند **اتصال** BiDi حتى لا تُعاد أحداث جلسة classic سابقة.
   `session.new`/`session.end` يصفّران buffer/subscriptions.
3. **Channel قابلة للاستدعاء** (سبب 4، `bidi.rs` reviver):
   `channel(msg)` و`channel.sendMessage(msg)` كلاهما يعمل.
   النوافذ الجديدة (create/window.open) تُحقن بـpreload scripts في
   أول مستند (`main.rs`، تعديل مشترك موثّق هنا) فتصل رسائل
   preload channel دون تنقل.
4. **خطاف log في preload المحرك** (سبب 5): `LOG_HOOK_JS` انتقل إلى
   `rapidon-engine` ويُثبَّت قبل سكربتات الصفحة؛ args حقيقية
   (remote values)، stackTrace من V8، وسجلات حقيقية لـ
   time/timeLog/timeEnd/count/countReset مع تحذيرات التكرار/الغياب.
   `drain_browser_log` في main.rs يمرّر args/stackTrace الحقيقية.
5. **realmDestroyed عند التنقل** (سبب 6، `main.rs`): عند تنقل
   الدرايفر وعند اكتشاف مستند جديد بالـsnapshot diff، قبل
   realmCreated الجديد، مع context/userContext؛ زرع جيل 0 عند
   synthetic وعدم حذف realm_gen عند contextDestroyed (`bidi.rs`).
6. **fragmentNavigated** (جزء من سبب 7، `main.rs`): التنقل لنفس
   الـfragment حدث fragment لا reload، وكل fragmentNavigated يحمل
   navigation id حقيقيًا (كان null) ويعيده أمر navigate.

لم تُزد أي مهلة، لا Mock، لا تعديل اختبارات WPT. تعديل اختبار مشروع
واحد: `tests/round5_b_driver_test.py` صار ينتظر الحدث الموقوف
(isBlocked) تحديدًا لأن أحداثًا buffered سابقة تُسلَّم عند الاشتراك
(دلالة spec) بدل أول حدث.

## القياس قبل/بعد

الثنائيات: قبل final8 ‏`target/wpt/rapidon-driver-under-test`
(80,673,880 بايت، SHA-256 ‏`6bd4abc5…e3605`)؛ بعد
`/tmp/r9/rapidon-driver-after3` (80,755,800 بايت، SHA-256
‏`42390b58…5969`، بناء release-dist من الشجرة المشتركة — قد يشمل
عمل العمال المتوازيين). الحزام نفسه `target/wpt/run_wpt.py`،
Python ‏`~/workspace/tools/python-standalone/bin/python3`.

اختبار انحدار جديد `tests/round9_bidi_events_test.py` (17 فحصًا
مسمّى: channel، buffered log، realmDestroyed/الجيل/الترتيب،
load-time log+args+stack، timers/counters، fetchError بسياق
التبويب، redirect hops، preflight، user-context harvest):
قبل **1/15** (فحصا args/stack مشروطان بنجاح load-time فلم يُحسبا)،
بعد **17/17**.

مجموعة WPT الفرعية المعنية (قبل من خام final8، بعد تشغيل واحد
بنفس الحزام؛ مجموعا قبل/بعد يختلفان في ملفين لاختلاف جمع
البارامترات: before_request_sent ‏33 مقابل 26 وcombined ‏10 مقابل 8):

| الملف | قبل pass/fail | بعد pass/fail |
|---|---|---|
| script/call_function/channel | 0/6 | **6/0** |
| script/add_preload_script/arguments | 0/9 | **8/1** |
| log/entry_added/text_tentative | 7/12 | **19/0** |
| log/entry_added/stacktrace | 0/9 | 0/9 |
| script/realm_destroyed/realm_destroyed | 4/15 | **7/12** |
| browsing_context/fragment_navigated | 8/14 | **17/5** |
| network/fetch_error/fetch_error | 0/14 | **11/3** |
| session/subscribe/contexts | 5/5 | **7/3** |
| session/subscribe/user_contexts | 5/3 | **8/0** |
| network/combined/network_events | 1/9 | **4/4** |
| network/before_request_sent | 9/24 | 9/17 |
| network/add_intercept/url_patterns | 44/25 | 44/25 |

المجموع في هذه الملفات: قبل 83 ناجحًا (مع url_patterns)، بعد 140.
`url_patterns` لم يتغير رغم أن مسبارًا مفردًا (intercept غير مطابق +
fetch لعنوان ميت) يعطي beforeRequestSent+fetchError فورًا؛ داخل
الملف تسبقه 44 حالة matching تترك طلبات موقوفة لا تُستكمل، فيُشتبه
بتسمّم جلسة/تراكم نوافذ — غير مثبت، ويحتاج تحقيقًا منفصلًا.
ترتيب الملفات يؤثر: تشغيل url_patterns أولًا سمّم ملفات لاحقة في
نفس الجلسة (subscribe هبط إلى 1/18) بينما وحدها 15/18.

عدم الانحدار على ثنائي بعد: round7_bidi ‏51/51، round5_b ‏67/67
(بعد تعديل الانتظار أعلاه؛ قبل التعديل 61/67 لأحداث buffered)،
round6_b ‏32/32، وcrash suites الثلاث **ALL PASS**
(js_hostile، recovery، stress ‏10,000 عملية/1,000 جلسة).
`cargo nextest` غير مثبّت في البيئة فلم تُشغَّل اختبارات vendor
به؛ ترجمة release-dist كاملة نجحت.

## ما بقي وسببه

- stacktrace ‏0/9: الحدث يصل لكن callFrames فارغة في صفحة inline
  https داخل WPT (المسبار المحلي http/data يعطي frames صحيحة)،
  وحدث javascript لخطأ load-time لا يصل — يحتاج تحقيق مسار
  تنفيذ سكربتات المستند مقابل preload.
- data URL/cache/service-worker network events، authRequired،
  add_intercept contexts/phases، data collector/disown: لم تُصلح.
- navigationFailed (CSP/مقاطعة/إغلاق)، document_location fragment،
  iframe realm/log scoping: جزئيًا باقية.
- حالة محرك (سبب 8: traverse_history إطار، locale workers، input
  إطار، geolocation watch، download): خارج أحداث BiDi، لم تُلمس.
- لا ادعاء نسبة WPT جديدة: لم تُشغَّل BiDi كاملة؛ الأرقام أعلاه
  مجموعة فرعية فقط.
