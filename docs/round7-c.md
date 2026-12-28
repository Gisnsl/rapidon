# جولة 7 — وكيل (ج): مسار اختبار Android تحت qemu + Bionic harness

التاريخ: 2026-12-27. النطاق: تجهيز وإثبات مسار الاختبار فقط؛ بناء V8/driver
وحزمة Termux عند وكلاء آخرين ولم يُلمس كودهم. لا نشر.

## الخلاصة

- مسار الاختبار جاهز ومثبت الطرفين: خادم aarch64/Bionic داخل qemu يستقبل
  اتصالات من المضيف، وعميل aarch64/Bionic داخل qemu يتصل بخادم على المضيف.
  **لا حاجة لأي port forwarding**: ‏qemu-user لا يعزل الشبكة أصلًا.
- سكربت `tests/android_harness_test.py` جاهز: يشغّل driver أندرويد تحت
  qemu (أو driver لينكس مباشرة لإثبات صحة الفحوصات) ويفحص `/status`،
  إنشاء session، goto لصفحات test server المشروع، title، execute JS،
  find + send_keys/click، capture + HAR، حذف session، مع قياس زمن الفتح
  وإنشاء الجلسة وgoto.
- الفحوصات نفسها مثبتة ضد driver لينكس الحالي: **19/19 PASS** ثلاث مرات.
  هذا إثبات صحة سكربت، **ليس** اختبار Android.
- مسار Android-mode في السكربت مثبت إطلاقًا ببيناري `bench` aarch64
  الموجود (اشتغل تحت qemu+Bionic وكشف السكربت خروجه المبكر نظيفًا)؛
  اختبار driver Android الحقيقي ينتظر البيناري من وكيل البناء.

## الـ harness: كيف يُشغَّل بيناري aarch64 Bionic

المصدر: `~/workspace/chromium-termux/harness/` (انظر `HARNESS_REPORT.md`
هناك): sysroot ‏(272MB) مستخرج من صورة أندرويد 35 arm64 الرسمية، فيه
`/system/bin` و`/system/lib64` و`/system/etc` (منها cacerts ‏145 شهادة)
و`/apex/com.android.runtime` (linker64 + Bionic libc/libm/libdl).

```bash
# روابط على المضيف حتى تحلّ مسارات أندرويد المطلقة (root، قابلة للإزالة)
ln -s ~/workspace/chromium-termux/harness/sysroot/system /system
ln -s ~/workspace/chromium-termux/harness/sysroot/apex /apex
ln -s ~/workspace/chromium-termux/harness/sysroot/linkerconfig /linkerconfig

qemu-aarch64 -L ~/workspace/chromium-termux/harness/sysroot \
  -E HOME=/tmp/rapidon-android-test-home \
  -E TMPDIR=/tmp/rapidon-android-test-home \
  <binary-aarch64> [args...]
```

ملاحظات بيئة مثبتة هذه الجولة:

- `qemu-aarch64` لم يكن موجودًا على PATH بداية الجولة (حُذف/تغيّرت الـVM
  منذ جولة Chromium)؛ أعيد تثبيته من deb مخزّن محليًا:
  `dpkg -i /var/cache/apt/archives/qemu-user_1%3a8.2.2+ds-0ubuntu1.20_amd64.deb`
  ‏(apt lists فارغة، `apt-get install qemu-user` يفشل). النسخة 8.2.2.
- روابط `/system` و`/apex` و`/linkerconfig` كانت موجودة أصلًا عند الفحص
  (وكيل موازٍ على الأرجح) وتُركت كما هي؛ السكربت ينشئها إن غابت ولا
  يحذف موجودًا أبدًا.
- تحذير `linker: Warning: failed to find generated linker configuration
  from "/linkerconfig/ld.config.txt"` يظهر دائمًا وهو غير مؤذٍ (يُولّد
  عند إقلاع أندرويد؛ الـlinker يكمل بالافتراضيات).
- `exe_shim.so` في الـharness كان لإصلاح exec أبناء Chromium عبر
  `/proc/self/exe`؛ الـdriver لا ينفّذ نفسه (grep: لا `current_exe` في
  rapidon-webdriver)، وprobe أظهر `/proc/self/exe` يشير للبيناري الضيف
  نفسه تحت qemu 8.2.2 — لا حاجة للـshim هنا.

## تجربة الاتصال (مثبتة فعليًا، 2026-12-27)

بُني probe صغير بـNDK ‏(`aarch64-linux-android24-clang`) بأنماط
serve/get/dns/info، وشُغّل تحت qemu+Bionic:

1. **خادم ضيف ← عميل مضيف**: ‏probe serve على `127.0.0.1:18444` داخل
   qemu؛ من المضيف `curl http://127.0.0.1:18444/status` ردّ
   `{"probe":"guest-server-ok"}` ثلاث مرات (curl مرتين + curl ثالث)،
   و`ss` أظهر المستمع باسم عملية `qemu-aarch64` على منفذ المضيف نفسه.
   أي: driver داخل qemu يربط منفذ المضيف مباشرة، والاتصال به من
   المضيف `http://127.0.0.1:<port>` بلا أي forwarding.
2. **عميل ضيف ← خادم مضيف**: test server المشروع على المضيف
   `127.0.0.1:18931`؛ ‏probe get داخل qemu جلب `/health` وردّ
   `{"ok": true, "service": "rapidon-testserver"}`. أي: صفحات
   `http://127.0.0.1:<testserver-port>/...` تصلها جلسات driver الضيف
   مباشرة (مع `--allow-private-network` لتجاوز SSRF guard).
3. **DNS**: ‏`getaddrinfo("localhost")` داخل الضيف نجح (127.0.0.1)،
   بينما `getaddrinfo("example.com")` علّق أكثر من 15 ثانية (timeout):
   لا netd/dnsproxyd في الـharness. **قيد عملي**: اختبارات harness
   تستخدم IP literals أو localhost فقط؛ أي goto لاسم خارجي سيعلّق في
   DNS. على جهاز حقيقي DNS يعمل عبر netd فهذا قيد harness لا منتج.
4. **بيئة الضيف** (probe info): ‏`uname machine=aarch64`، النواة نواة
   المضيف، uid=0 (مضيف)، `/tmp` هو /tmp المضيف وقابل للكتابة،
   `/data` و`/data/local/tmp` و`/sdcard` **غير موجودة**،
   `/system/etc/security/cacerts` موجود، `HOME`/`TMPDIR` يمرّان بـ`-E`.

### خط أساس bench تحت qemu (محاكاة، ليس أداء جهاز)

```
$ qemu-aarch64 -L <sysroot> target/aarch64-linux-android/release-dist/examples/bench 200 10
rapidon-network local bench: 200 requests, concurrency 10, elapsed 0.196s, 1019 req/s, 0.98 ms/req avg
# وعبر سكربت الاختبار (2000/50): 760 req/s, 1.32 ms/req avg, elapsed 2.632s
```

(المقارنة التاريخية في ANDROID.md: ‏1863 req/s لنفس 200/10 — تذبذب
حمل الـVM؛ الأرقام للمقارنة النسبية داخل نفس الجولة فقط.)

## سكربت الاختبار

`tests/android_harness_test.py` — وسيط واحد مسار البيناري، والوضع
يُكتشف من ELF e_machine ‏(183=aarch64 ← Android/qemu، ‏62=x86-64 ←
Linux مباشر مع تنبيه صريح أنه ليس اختبار Android):

```bash
# فور جهوز driver Android:
python3 tests/android_harness_test.py <path-to-rapidon-driver-android>
# إثبات صحة الفحوصات ضد driver لينكس الحالي:
python3 tests/android_harness_test.py dist-variants/rapidon-driver-round6-norender
# خيارات: --mode android|linux --qemu PATH --sysroot PATH
#         --port N --testserver-port N --ready-timeout SECONDS
#         (افتراضي الانتظار: 180ث Android/qemu، 30ث Linux)
```

ما يفعله: يشغّل test server المشروع على المضيف، يطلق driver
(`--host 127.0.0.1 --port <حر> --allow-private-network`، وHOME/TMPDIR
في `/tmp/rapidon-android-test-home`)، ينتظر `/status` مع كشف الخروج
المبكر، ثم: session بـ`captureNetwork:true` ← goto `/js` ← title
‏`JS DOM Test` ← execute JS (حساب + DOM) ← click `#mutate-btn` والتحقق
أن العنوان صار `After JS` ← goto `/elements` ← title ← clear +
send_keys على `#text-input` والتحقق من property value ← click
`#counter-btn` والتحقق أن `#counter` = ‏`1` ← capture requests فيها
`/js` و`/elements` ← HAR 1.2 فيه `/js` ← حذف session ← `/status` ما
زال ready ← SIGTERM للـdriver وتقرير rc. مخرجات PASS/FAIL مسماة +
ملخص JSON بالأزمنة؛ exit غير صفري عند أي فشل. على هذه الـVM يعيد
تشغيل نفسه بـPYTHONPATH للـstdlib المستعادة تلقائيًا (stdlib النظام
مجرّدة من json/http)؛ على Python طبيعي/Termux لا يفعل شيئًا.

### نتيجة إثبات الفحوصات (Linux، ليست Android)

ثلاث تشغيلات ضد `dist-variants/rapidon-driver-round6-norender`:
**19/19 PASS** كلها، SIGTERM rc=0. خط الأساس (أزمنة لينكس x86-64 على
هذه الـVM، للمقارنة فقط):

| القياس | تشغيل 1 | تشغيل 2 | تشغيل 3 |
|---|---|---|---|
| cold open (spawn ← /status ready) | 0.311s | 0.112s | 0.105s |
| session create | 0.073s | 0.006s | 0.006s |
| goto /js | 0.439s | 0.106s | 0.172s |

### نتيجة مسار Android-mode (بيناري bench، ليس driver)

```
binary=.../target/aarch64-linux-android/release-dist/examples/bench e_machine=183 mode=android
PASS testserver ready / PASS sysroot present / symlinks present
launch: qemu-aarch64 -L .../sysroot -E HOME=... -E TMPDIR=... bench --host 127.0.0.1 --port 38393 ...
FAIL driver /status ready :: driver exited early rc=0
driver output: rapidon-network local bench: 2000 requests, concurrency 50, elapsed 2.632s, 760 req/s
EXIT:1
```

أي: الإطلاق تحت qemu+Bionic يعمل، وكشف «ليس خادمًا/خرج مبكرًا» يعمل
بدون تعليق. الفشل هنا متوقع ومقصود كإثبات مسار.

## متطلبات تشغيل driver على Termux فعليًا

- **DT_NEEDED المتوقعة**: ‏`libc.so` و`libm.so` و`libdl.so` فقط —
  هذا ما أظهره `llvm-readelf -d` على بيناري bench الأندرويدي المبني
  بنفس الـtoolchain، وكلها من Bionic النظام (لا تُشحن). إن ظهر
  `libc++_shared.so` في driver النهائي (ربط C++ ديناميكي) فيجب شحنها
  بجانب البيناري وتشغيله بـ`LD_LIBRARY_PATH=$PWD`؛ التحقق بأمر
  readelf في قائمة الجهاز أدناه قبل أي ادعاء.
- **ملفات بيانات**: لا شيء إلزامي معروف — TLS بـrustls + webpki-roots
  المدمجة (لا اعتماد على cacerts النظام)، ولا مسارات `/data` أو
  `/sdcard` في كود webdriver. مجلدات مؤقتة (uploads/downloads) تحت
  `std::env::temp_dir()` أي `$TMPDIR` ‏(في Termux: ‏`$PREFIX/tmp`
  موجود)؛ profiles عند طلبها فقط. نسخة render (screenshot/print)
  قد تحتاج خطوطًا — غير مثبت، يُفحص عند وجودها.
- **منافذ**: الافتراضي 4444 على 127.0.0.1؛ أي منفذ >1024 بلا root.
  لا صلاحية خاصة؛ Termux عنده INTERNET أصلًا.
- **صلاحيات/قيود أندرويد**: البيناري يجب أن يكون داخل `$HOME` في
  Termux مع `chmod +x` — `/sdcard` ‏noexec ولن يعمل منه. إبقاء الجلسة
  حية: `termux-wake-lock` اختياري ضد قتل الخلفية. متغيرات اختيارية:
  `OBSCURA_PROXY`، `RAPIDON_DRIVER_TOKEN`.
- **DNS/TLS على الجهاز**: DNS عبر netd الحقيقي (قيد التعليق خاص
  بالـharness)، وTLS لعناوين حقيقية لم يُختبر بعد من بيناري أندرويد
  (loopback HTTP فقط حتى الآن).

## قائمة تحقق جهاز المستخدم الحقيقي (أوامر حرفية)

يرسلها المستخدم من Termux ويرجع بالمخرجات كما هي:

```bash
uname -a
getprop ro.build.version.release; getprop ro.product.cpu.abi
cd ~ && ls -l rapidon-driver && chmod +x rapidon-driver
./rapidon-driver --version; echo "rc=$?"
pkg install -y binutils >/dev/null 2>&1; readelf -d ./rapidon-driver | grep NEEDED
time ./rapidon-driver --port 4444 --allow-private-network &
sleep 2; curl -s http://127.0.0.1:4444/status; echo
curl -s -X POST http://127.0.0.1:4444/session -H 'Content-Type: application/json' \
  -d '{"capabilities":{"alwaysMatch":{"browserName":"rapidon","rapidon:options":{"captureNetwork":true}}}}'; echo
# انسخ sessionId من الرد أعلاه مكان SID:
SID=ضع-المعرف-هنا
curl -s -X POST http://127.0.0.1:4444/session/$SID/url -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com/"}'; echo
curl -s http://127.0.0.1:4444/session/$SID/title; echo
curl -s -X POST http://127.0.0.1:4444/session/$SID/execute/sync -H 'Content-Type: application/json' \
  -d '{"script":"return document.title","args":[]}'; echo
curl -s http://127.0.0.1:4444/session/$SID/rapidon/network/har | head -c 400; echo
curl -s -X DELETE http://127.0.0.1:4444/session/$SID; echo
kill %1; sleep 1; echo done
head -3 /proc/meminfo; df -h $HOME | tail -1
```

إن توفرت نسخة المشروع على الجهاز، البديل الأشمل:
`python3 tests/android_harness_test.py ~/rapidon-driver --mode linux`
‏(وضع linux هنا يعني «تشغيل مباشر بلا qemu» على الجهاز نفسه؛ التسمية
في المخرجات لا تعني أنه اختبار لينكس — يُقرأ مع `uname` أعلاه).

## قيود وحدود صريحة

- لا driver Android موجود بعد عندي؛ كل ما أُثبت هو المسار والفحوصات
  وخط الأساس، لا تشغيل driver على Bionic.
- أزمنة qemu محاكاة؛ لا تُقارن بأداء جهاز ولا بـSelenium.
- DNS الخارجي يعلّق في الـharness؛ goto خارجي داخل qemu غير قابل
  للاختبار هنا (IP/localhost فقط).
- SIGTERM عبر qemu للضيف لم يُثبت مع driver حقيقي (السكربت يرسله
  لعملية qemu ويقتل بعد 30ث إن لم يخرج).
- لا `/data`/`/sdcard`/صلاحيات أندرويد حقيقية في الـharness؛ سلوك
  W^X وnoexec وقتل الخلفية يُثبت على الجهاز فقط.
