# qx इंस्टॉल करें

[English](../INSTALL.md) | [简体中文](INSTALL.zh-CN.md) | [日本語](INSTALL.ja.md) | [한국어](INSTALL.ko.md) | [Español](INSTALL.es.md) | [Português (Brasil)](INSTALL.pt-BR.md) | [Deutsch](INSTALL.de.md) | [Français](INSTALL.fr.md) | [Русский](INSTALL.ru.md) | **हिन्दी**

यह पेज [INSTALL.md](../INSTALL.md) का अनुवाद है। दोनों में अंतर होने पर अंग्रेज़ी पेज सही माना जाए।

qx 64-बिट Windows 10 और 11 पर, x64 और ARM64 दोनों तरह के PC पर चलता है। नीचे दिया हर तरीका `qx.exe` को
`%USERPROFILE%\.cargo\bin` में (या `CARGO_HOME` सेट होने पर `%CARGO_HOME%\bin` में) पहुँचाकर पूरा होता है। `qx setup`
आपके एजेंटों के कॉन्फ़िगरेशन में यही पाथ लिखता है। किसी भी तरीके के लिए एडमिन अधिकार नहीं चाहिए।

| तरीका | आपको क्या चाहिए | आपको क्या मिलता है |
|---|---|---|
| [एक-पंक्ति इंस्टॉलर](#एक-पंक्ति-इंस्टॉलर) | कुछ अतिरिक्त नहीं | नवीनतम रिलीज़, जिसे उसके SHA-256 हैश से जाँचा गया है |
| [रिलीज़ ज़िप](#रिलीज़-ज़िप) | एक ब्राउज़र | वही फ़ाइलें, हाथ से इंस्टॉल की गईं; ऑफ़लाइन भी काम करता है |
| [cargo install](#cargo-install) | Rust 1.82 या नया | सोर्स से बना बिल्ड: नवीनतम `master`, कोई रिलीज़ टैग या कोई कमिट |
| [क्लोन से](#क्लोन-से) | Rust 1.82 या नया, Git | ऐसा बिल्ड जिसे आप बदल सकते हैं |

इनमें से किसी के भी बाद [अपने एजेंट सेट अप करें](#अपने-एजेंट-सेट-अप-करें) पर जाएँ।

## एक-पंक्ति इंस्टॉलर

PowerShell:

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

कमांड प्रॉम्प्ट (cmd):

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

यह स्क्रिप्ट:

1. नवीनतम रिलीज़ से `qx-x86_64-pc-windows-msvc.zip` (ARM64 पर `qx-aarch64-pc-windows-msvc.zip`) और `SHA256SUMS` डाउनलोड करती है।
2. ज़िप का SHA-256 हैश `SHA256SUMS` से मेल न खाए, तो कुछ भी इंस्टॉल किए बिना रुक जाती है।
3. `qx deploy` चलाती है, जो `qx.exe` को ऊपर बताए फ़ोल्डर में कॉपी करता है।
4. उस फ़ोल्डर को आपके उपयोगकर्ता `PATH` में जोड़ती है, अगर वह पहले से वहाँ नहीं है। इसके बाद नया टर्मिनल खोलें।

`-ExecutionPolicy Bypass` सिर्फ़ उसी एक PowerShell प्रोसेस पर लागू होता है।

### इंस्टॉलर विकल्प

ये एनवायरनमेंट वेरिएबल कमांड से पहले सेट करें। `irm | iex` स्क्रिप्ट को आर्ग्युमेंट नहीं दे सकता।

| वेरिएबल | असर |
|---|---|
| `QX_VERSION` | नवीनतम की जगह यह रिलीज़ टैग इंस्टॉल करता है, जैसे `v1.0.0` |
| `QX_REPO` | किसी दूसरे रिपॉज़िटरी की रिलीज़ से इंस्टॉल करता है, जैसे किसी फ़ोर्क से: `you/qx` |
| `QX_ZIP` | पहले से डाउनलोड की हुई रिलीज़ ज़िप इंस्टॉल करता है; `SHA256SUMS` उसी फ़ोल्डर में होनी चाहिए |
| `QX_NO_MODIFY_PATH` | `1` सेट करने पर आपका `PATH` जस का तस रहता है |

PowerShell:

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

कमांड प्रॉम्प्ट:

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### चलाने से पहले स्क्रिप्ट पढ़ें

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

हर रिलीज़ में `install.ps1` की एक कॉपी भी होती है, जो उसकी `SHA256SUMS` में दर्ज है।

## रिलीज़ ज़िप

1. <https://github.com/Tlkh201313/qx/releases/latest> खोलें और `SHA256SUMS` तथा एक ज़िप डाउनलोड करें:
   - `qx-x86_64-pc-windows-msvc.zip` ज़्यादातर PC के लिए (Intel या AMD)।
   - `qx-aarch64-pc-windows-msvc.zip` ARM64 PC के लिए (जैसे Snapdragon)।

   यह देखने के लिए कि आपके पास कौन-सा है, PowerShell में `$env:PROCESSOR_ARCHITECTURE` चलाएँ: `AMD64` या `ARM64`।
   नीचे की कमांड x64 वाला नाम इस्तेमाल करती हैं; ARM64 पर उसकी जगह `qx-aarch64-pc-windows-msvc.zip` इस्तेमाल करें।

2. डाउनलोड वाले फ़ोल्डर में टर्मिनल खोलें (उदाहरण के लिए PowerShell में `cd $HOME\Downloads`) और
   हैश जाँचें। छपा हुआ हैश `SHA256SUMS` में उस ज़िप की पंक्ति के बराबर होना चाहिए।

   PowerShell:

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   कमांड प्रॉम्प्ट:

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   Git Bash यह जाँच आपके लिए कर देता है और `OK` छापता है:

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. ज़िप खोलें और इंस्टॉल करें।

   PowerShell:

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx -Force
   .\qx\qx.exe deploy
   ```

   कमांड प्रॉम्प्ट:

   ```bat
   if not exist qx mkdir qx
   tar -xf qx-x86_64-pc-windows-msvc.zip -C qx
   qx\qx.exe deploy
   ```

   Git Bash:

   ```bash
   unzip -o qx-x86_64-pc-windows-msvc.zip -d qx
   ./qx/qx.exe deploy
   ```

4. अगर नए टर्मिनल में `qx` नहीं मिलता, तो `%USERPROFILE%\.cargo\bin` को अपने उपयोगकर्ता `PATH` में जोड़ें,
   या इंस्टॉलर स्क्रिप्ट से अपनी डाउनलोड की हुई ज़िप इंस्टॉल करें, जो यह चरण कर देती है:

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex; Remove-Item Env:QX_ZIP
   ```

**ऑफ़लाइन PC:** किसी रिलीज़ से ज़िप, `SHA256SUMS` और `install.ps1` को उस PC के एक फ़ोल्डर में कॉपी करें,
उसी फ़ोल्डर में PowerShell खोलें, फिर यह चलाएँ:

```powershell
$env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
Remove-Item Env:QX_ZIP
```

## cargo install

आपको [Rust](https://rustup.rs) 1.82 या नया चाहिए, उसके डिफ़ॉल्ट Windows टूलचेन (MSVC; rustup ज़रूरी Visual Studio C++
Build Tools इंस्टॉल करने का विकल्प देता है) के साथ। कमांड PowerShell, कमांड प्रॉम्प्ट और Git Bash में एक जैसी हैं। पहली कमांड नवीनतम `master` बनाती है,
दूसरी कोई रिलीज़, तीसरी कोई एक कमिट:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked
```

cargo `qx.exe` को सीधे `%USERPROFILE%\.cargo\bin` में रखता है, इसलिए `deploy` चरण नहीं है। अगर वहाँ किसी दूसरे
इंस्टॉल तरीके की `qx.exe` पहले से है, तो cargo `binary qx.exe already exists in destination` के साथ रुक जाता है;
उसे बदलने के लिए `--force` जोड़ें।

`cargo install qx` न चलाएँ: crates.io पर `qx` नाम एक असंबंधित प्रोजेक्ट का है।

## क्लोन से

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

Git Bash में आख़िरी पंक्ति `./target/release/qx.exe deploy` होती है। क्लोन से `cargo install --path . --locked`
भी काम करता है।

## अपने एजेंट सेट अप करें

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

फिर अपने एजेंट रीस्टार्ट करें। `qx setup` हर कॉन्फ़िगरेशन में सिर्फ़ qx की प्रविष्टि बदलता है और फ़ाइल के बगल में
बैकअप रखता है (`<name>.qx-bak`)। किसी एक एजेंट को सेट अप करने के लिए उसका नाम दें: `qx setup claude-code`। समर्थित सभी
एजेंट [README](../README.md#works-with) में सूचीबद्ध हैं।

## अपडेट करें

वही इंस्टॉल कमांड दोबारा चलाएँ। `qx deploy` `qx.exe` को तब भी बदल देता है जब एजेंट उसे चला रहे हों: चल रही कॉपियाँ बंद होने तक
पुरानी फ़ाइल थामे रहती हैं, और अगला deploy उस पुरानी फ़ाइल को हटा देता है। `cargo install` ऐसी `qx.exe` को नहीं बदल सकता जिसे कोई एजेंट
चला रहा हो (`Access is denied`)। पहले अपने एजेंट बंद करें, या किसी दूसरे फ़ोल्डर में बिल्ड करें और वहीं से इंस्टॉल करें:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## अनइंस्टॉल करें

1. अपने हर एजेंट के कॉन्फ़िगरेशन से qx हटाएँ, फिर अपने एजेंट बंद करें (Windows ऐसी `qx.exe` को नहीं हटा सकता
   जो अब भी चल रही हो):

   ```powershell
   qx setup --remove all
   ```

2. `qx.exe` और deploy द्वारा उसके बगल में छोड़ी गई कोई भी पुरानी कॉपी (`qx.exe.old-<number>`) हटाएँ:

   ```powershell
   Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe*"
   ```

   `CARGO_HOME` सेट होने पर फ़ाइलें `$env:CARGO_HOME\bin` में होती हैं। `cargo install` के बाद इसकी जगह
   `cargo uninstall qx` `qx.exe` को हटा देता है।

3. qx अपनी बचत की बही, कमांड इतिहास, ऑडिट लॉग और कैश `%LOCALAPPDATA%\qx` में रखता है, और पूरे कमांड आउटपुट
   `%TEMP%\qx-spool` में। इन्हें हटाने के लिए दोनों फ़ोल्डर हटाएँ।

4. इंस्टॉलर ने `%USERPROFILE%\.cargo\bin` को आपके उपयोगकर्ता `PATH` में जोड़ा था। अगर Rust उसका उपयोग करता है, तो उसे रहने दें।
   वरना Win+R दबाएँ और `rundll32 sysdm.cpl,EditEnvironmentVariables` चलाएँ; खुलने वाली विंडो में अपने उपयोगकर्ता वेरिएबल में से
   `Path` चुनें, **संपादित करें** पर क्लिक करें और वह प्रविष्टि हटा दें।

## समस्या निवारण

| समस्या | समाधान |
|---|---|
| `qx` पहचाना नहीं गया | नया टर्मिनल खोलें। फिर भी न चले, तो जाँचें कि `PATH` में इस पेज की शुरुआत में बताया गया फ़ोल्डर है। |
| इंस्टॉलर कहता है कि हैश मेल नहीं खाता | डाउनलोड अधूरा रह गया या बदल गया। उसे दोबारा चलाएँ; उस ज़िप को इंस्टॉल न करें। |
| `qx setup` कहता है कि `qx.exe` मौजूद नहीं है | `qx.exe` ऊपर बताए फ़ोल्डर में नहीं है। आपके पास जो कॉपी है, उसी से `qx deploy` चलाएँ। |
| कोई एजेंट अब भी पुराना qx इस्तेमाल करता है | एजेंट को रीस्टार्ट करें। `qx doctor` दिखाता है कि हर एजेंट किस `qx.exe` की ओर इशारा करता है। |
