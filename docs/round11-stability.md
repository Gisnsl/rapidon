# RAPIDON — استقرار (2026-12-28، عامل الاستقرار، إعادة تشغيل)

## 1) متقلب `perform_actions::test_no_dblclick`

إعادة إنتاج: تسلسل WPT حرفيًا (نفس الجلسة، تنقل لنفس صفحة
`test_actions.html`، حركة لمركز `#outer`، نقرة، pause ‏650ms،
نقرة) على render النهائي لجولة classic: فشل 1/20 ثم 3/40 ثم
4/80، والفشل دائمًا 6 أحداث بدل 7 — أول `mousemove` مفقودة،
لا `dblclick` زائدة. مستمعات التقاط/bubble مثبّتة عبر execute
رأت الحركة، ومستمع الصفحة على window (المسجل في
DOMContentLoaded) لم يرها، ولا مستمع `load` على window، بينما
مستمعات العناصر/document سليمة. تصغير الحالة: مستمعات window
المسجلة قبل مستمعات عناصر إضافية تضيع (~5%)، والمسجلة بعدها
تنجو (interleaved: ‏win1-win3 ضاعت وwin4 نجا، 5/160).

السبب الجذري: مستمعات window كانت في سجل WeakMap في
bootstrap المحرك (`_eventTargetListeners` بمفتاح wrapper)؛
الضياع يحدث أثناء مرحلة تحميل المستند بعد تسجيل
DOMContentLoaded. الإصلاح في
`vendor/obscura/crates/obscura-js/js/bootstrap.js`: مستمعات
window في Map قوية مخصصة (`_windowListeners`) — window يعيش
عمر الـrealm كله فلا تسريب beyondه؛ بقية الأهداف كما هي.

إثبات بعد الإصلاح (مبني من الشجرة، release): norender
interleaved ‏160/160 وتسلسل WPT ‏60/60 ثم 120/120 تحت حمل
3 أنوية مشغولة؛ render تسلسل WPT ‏120/120. قبل: ~5% فشل
لكل تكرار. انحدار: round10 actions ‏17/17 وround4 ‏80/80
على render بعد الإصلاح. اختبار انحدار:
`tests/round11_stability_test.py` (تكرارات قابلة للضبط).

## 2) موت درايفر متقلب في `crash_js_hostile` على norender

إعادة إنتاج: تشغيلات متوازية تحت حمل CPU: مات درايفر واحد من
4 بـrc=-5 عند أول حالة (infinite-loop)، وstderr الملتقط:
`Fatal process out of memory: Oilpan: CagedHeap reservation`.
قياس أول JS init لكل حد RLIMIT_AS (norender قبل الإصلاح):
38GiB ‏2/24 موت، 40 ‏1/24، 42 ‏3/24، 44 ‏5/60، 45 ‏3/12،
48 ‏1/18 (وحد الاختبار كان 48GiB)، 49-51 ‏0/36، 52 ‏0/24.
strace: V8 يحاول حجز قفص 48GiB ثم يرجع لـ32GiB؛ في نطاق
38-48GiB يجهض أحيانًا بدل الرجوع. عتبة الحارس القديمة
36GiB لم تكن آمنة.

الإصلاح: عتبة حارس العناوين
(`crates/rapidon-webdriver/src/address_space.rs`) ‏36←52GiB:
تحت 52GiB يُرفض JS init صراحة بخطأ واضح والدرايفر يبقى حيًا
(جلسة كسولة وأوامر غير JS تعمل)، بدل موت عملية ~5%.
`crash_js_hostile_test.py` صار حدّه 64GiB (فوق العتبة، ما
زال حدًا حقيقيًا ضد قنبلة تخصيص) و
`round7_address_space_test.py` صار سيناريوه الأوسط 56GiB
(cap ‏5). أثر معلن: من يضبط `ulimit -v` بين 36 و52GiB يفقد
JS صراحة بدل أن يعمل غالبًا ويموت أحيانًا؛ الافتراضي
(unlimited) وحدود cgroup لا تتأثر.

إثبات بعد الإصلاح: حدود 38/44/48GiB: رفض صريح 12/12 لكل حد
والدرايفر حي rc=0؛ 52/64GiB: JS يعمل 12/12 لكل حد.
`crash_js_hostile` norender ‏8/8 متسلسلة و4/4 متوازية تحت
حمل CPU وrender ‏2/2، ALL PASS. `round7_address_space`
‏30/30 ووحدات address_space ‏4/4.

## 3) Stress موسع وذاكرة

على norender بعد الإصلاحين (release، جهاز مشترك الحمل):

- `crash_stress --ops 20000 --sessions 2000 --threads 8
  --per-thread 500`: ‏ALL PASS. ‏20,000 عملية مختلطة أخطاء 0
  (120.1s)، ‏2,000 جلسة إنشاء/حذف (3.0s)، ‏8×500 متزامن
  أخطاء 0. RSS: بداية 9,272KiB، بعد hostile ‏42,180، بعد
  ops ‏1,008,184 (احتفاظ V8 heap)، بعد sessions ‏213,228
  (تحرر، لا تسريب رتيب)، نهاية 337,136؛ نمو 327,864KiB
  داخل حد الاختبار 512MiB.
- دورات تنقل+execute+find ‏500 في جلسة واحدة: RSS من
  46,064KiB عند دورة 50 إلى 54,160 عند 499 (+8MiB، والمنحنى
  يتباطأ: آخر 200 دورة +0.8MiB)، بعد حذف الجلسة 52,024.
- دورات إنشاء/حذف جلسة 500 (كل عاشرة تنقل+JS): RSS ثابت
  53,844-55,896KiB بلا اتجاه صاعد.

## ملفات معدلة

- `vendor/obscura/crates/obscura-js/js/bootstrap.js`
- `crates/rapidon-webdriver/src/address_space.rs`
- `tests/crash_js_hostile_test.py`،
  `tests/round7_address_space_test.py`
- `tests/round11_stability_test.py` (جديد)، هذه الوثيقة
