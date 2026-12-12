# Yol haritası

[English](ROADMAP.md) · **Türkçe**

Plan, aşamalar dizisidir. Her aşama somut bir kontrolle biter. Baştan sona
geçerli kural şudur: yular mümkün olan en erken noktada kendi geliştirmesinde
kullanılır; bir aşamanın çıktısı çalışmaya yetecek kadar iyi değilse sıradaki
aşama başlamaz.

İlk açık sürüm olan v0.1, 0-5 arası aşamaları kapsar.

## Şu anki durum

- **0. aşama bitti.** Çalışma alanı derleniyor; CI, macOS, Linux ve Windows'ta
  biçimlendirmeyi, lint kontrollerini ve testleri çalıştırıyor.
- **1. aşama tamamlandı.** İki sağlayıcı istemcisi, ajan döngüsü, dört araç
  ve satır tabanlı komut satırı hazır. Uçtan uca testler, gerçek programı iki
  API'yi de taklit eden yerel sahte sunuculara karşı çalıştırıyor: program bir
  dosyayı okuyor, içindeki hatayı düzeltiyor, bir kabuk komutu çalıştırıyor ve
  yanıt veriyor; bu, üç platformda da geçiyor. 30.11.2026'da ilk kez canlı bir
  modelle, macOS'te, ChatGPT aboneliğiyle giriş yapılarak çalıştı: üç adımlık
  gerçek bir görevde bir dosyayı okudu, hatayı buldu, `edit` ile düzeltti,
  testi `shell` ile çalıştırdı ve sonucu bildirdi. Böylece aşamanın ölçütü
  ("küçük bir depoda verilen hatayı bulup düzeltir") karşılandı. Canlı olarak
  hâlâ doğrulanmayanlar: Anthropic API'si, OpenAI'ın API anahtarıyla
  kullanımı ve Linux ya da Windows'ta herhangi bir canlı çalıştırma. Bunlar
  yalnızca sahte sunuculara karşı yapılan testlerle sınanıyor.
- **Claude abonelik girişi, Anthropic'in onaylamadığı bir seçenek olarak uygulandı.**
  `yular login anthropic`, yular'ın kendi OAuth girişini ve kimlik bilgilerini
  kullanır; yenileme, çıkış, API anahtarı önceliği ve yerel sahte sunucu testleri
  vardır. Anthropic'in koşulları abonelikle girişi kendi uygulamalarıyla sınırlar;
  bu yol koşulları ihlal edebilir, hesabın sınırlandırılmasına veya askıya
  alınmasına yol açabilir. Anthropic istediği anda engelleyebilir; istekler
  ücretli ek kullanım olarak faturalandırılabilir. Desteklenen yol API
  anahtarıdır. Canlı Claude girişi veya isteği denenmedi; gerçek kabul ve
  ücretlendirme doğrulanmadı. Testler macOS'te çalıştı; Linux/Windows'ta
  çalıştırma doğrulanmadı. Ayrıntılar [README'de](../README.tr.md#claude-aboneliğiyle-kullanım-anthropic-tarafından-onaylanmıyor).
- **2. aşama uygulandı.** CLI, serileştirilebilir komut/olay protokolüyle
  oturum aktörüne bağlanıyor. Geçmiş ve tur özetleri SQLite'a kaydediliyor;
  kapatılan oturum aynı sistem istemiyle devam ediyor. İzin kuralları,
  hatırlanan seçimler, iptal ve proje talimatları çekirdeğe bağlandı. Testler
  çekirdeği arayüz olmadan çalıştırıyor ve yerel sahte sağlayıcılarla ayrı CLI
  süreçleri arasında devam etmeyi kontrol ediyor. Bu değişiklik macOS'te
  doğrulandı; Linux/Windows CI kontrolü ve yeni oturum akışıyla canlı kullanım
  henüz doğrulanmadı. Windows'ta Ctrl-C davranışı gerçek konsolda denenmeli.
  Sandbox, olayları yeniden oynatma, istem kuyruğu ve bağlam sıkıştırma yok.
- **3. aşama uygulandı (12.12.2026 itibarıyla).** Terminalde yalın `yular`
  yazmak satır içi bir arayüz açar (`crates/yular-tui`): akışlı çıktı, onay
  diyalogları, fark önizlemeleri, oturum seçicisi, slash komutları, kuyruğa alınan
  girdi ve İngilizce ile Türkçe metinler. Betiklenebilir etkileşimsiz mod
  (`--json`) zaten vardı. Arayüzün mantığı ve boyayıcısı birim testleriyle ve
  teste özel bir sanal terminalle sınanıyor. Gerçek bir terminalde (Windows
  Terminal, Warp, macOS ya da Linux terminalleri) elle kullanılmadı ve
  arayüzden canlı bir model çalıştırılmadı; bu yüzden aşamanın ölçütü ("günlük
  işte kullanılacak kadar iyidir") hâlâ açık. Bilinen sınırlar için
  [README'ye](../README.tr.md#etkileşimli-arayüz) bakın.
- **4. aşamaya başlandı (12.12.2026 itibarıyla).** Şimdiye kadar yapılanlar:
  iki istek yolunda da Anthropic prompt cache kesme noktaları (canlı hizmette
  önbellek isabeti doğrulanmadı); tüm model istemcilerinde bağlantı (30 sn) ve
  boşta kalma (5 dk) zaman aşımı; bir model çağrısı çıktısından hiçbir şey
  gösterilmeden geçici bir nedenle (istek sınırı, aşırı yük, ağ, geçici 5xx)
  başarısız olduğunda kesilebilir, üstel geri çekilmeli yeniden deneme; yeni
  `retrying` protokol olayıyla duyuruluyor (protokol sürümü 2; yalnız sahte
  sunuculara karşı sınandı); bir MCP istemcisi (`crates/yular-mcp`):
  kullanıcının kendi `mcp.toml` dosyasında (asla bir proje dosyasında değil)
  listelenen sunucular yular'la birlikte bir kez başlar, araçları yerleşik
  araçların yanında sunulur, kullanıcının o aracı adıyla anan bir izin kuralı
  yoksa her çağrı onay ister, `/mcp` ve `yular mcp` sunucuları raporlar.
  Sınırları: yalnız stdio sunucuları, yalnız araçlar (kaynak, istem ya da
  örnekleme yok), `2025-11-25`'e kadar `initialize` el sıkışmalı revizyonlar
  (`2026-07-28` değil) ve açılışta bir kez okunan araç listesi. Bellek içi ve
  başlayamayan sunuculara karşı sınandı, Windows'ta `yular mcp` ile elle
  çalıştırıldı; henüz canlı bir model MCP aracı çağırmadı. Bağlam sıkıştırma:
  uzun bir konuşmanın eski kısmı aynı modelin yazdığı bir özetle değiştirilir;
  en yeni mesajlar kelimesi kelimesine korunur, değiştirilenler oturum
  veritabanında arşivlenir (biçim sürümü 3). Bu `/compact` ile, son çağrının
  girdisi 150.000 tokeni aştıktan sonra bir model çağrısından önce
  kendiliğinden ve sağlayıcı bir isteğin sığmadığını bildirdiğinde kurtarma
  olarak olur; kurtarmadan sonra aynı çağrı bir kez daha yapılır. Bağlamı taşan
  bir oturum artık kilitlenmiyor. Yeni `compact` komutu ve sıkıştırma olayları
  (protokol sürümü 3); yalnız sahte sağlayıcılara karşı sınandı, sağlayıcıların
  "fazla uzun" hataları canlıda görülmedi. Sürüyor: panik yalıtımı ve `read`
  aracına toplam boyut sınırı. Yapılmayanlar: canlı maliyet göstergesi, arka
  plan süreçleri ve sandbox.

| Aşama | Ne yapılır | Bitti ölçütü | Durum |
|---|---|---|---|
| **0. Hazırlık** | Depo, lisanslar, çalışma alanı iskeleti, üç platformda CI | Çalışma alanı macOS, Linux ve Windows'ta derlenir, testler geçer | Bitti |
| **1. En küçük çalışan döngü** | Streaming sağlayıcı istemcileri, ajan döngüsü, dört araç (oku, yaz, düzenle, kabuk), düz terminal çıktısı | Küçük bir depoda verilen hatayı bulup düzeltir | Bitti (macOS'te ChatGPT aboneliğiyle canlı kontrol) |
| **2. Çekirdek mimari** | Çekirdek–arayüz protokolü, oturum deposu, izin sistemi, çalışan ajanı durdurma, proje talimat dosyaları | Kapatılan oturum kaldığı yerden devam eder; çekirdek arayüz olmadan test edilir | Uygulandı (macOS testleri; Linux/Windows doğrulaması bekleniyor) |
| **3. Terminal arayüzü** | Akışlı çıktı, izin diyalogları, fark görünümü, oturum listesi, betiklenebilir etkileşimsiz mod | Günlük işte kullanılacak kadar iyidir | Uygulandı (gerçek terminalde elle doğrulama bekleniyor) |
| **4. Sağlamlık** | Bağlam sıkıştırma, prompt cache, canlı maliyet göstergesi, hata kurtarma, arka plan süreçleri, sandbox, MCP istemcisi | Birkaç saatlik oturum çökmez ve bağlamını kaybetmez | Sürüyor |
| **5. İlk açık sürüm (v0.1)** | Belgeler, sürüm derlemeleri, tek komutla kurulum | Yeni biri tek komutla kurup kullanır | Başlanmadı |
| **6. Masaüstü uygulaması** | Çekirdeğin gömülü olduğu Tauri kabuğu: sohbet, fark görüntüleyici, oturum sekmeleri | Aynı oturum iki arayüzden de tutarlı açılır | Başlanmadı |
| **7. Çoklu model ve alt ajanlar** | Başka sağlayıcılar, yedek zincirler, ayrı worktree'lerde alt ajanlar, model yönlendirme tablosu, bütçeler, çekirdeği başka makinede çalıştırma | Güçlü model planlar, ucuz model uygular, maliyet dökümü görünür | Başlanmadı |
| **8. Temelin ötesi** | Geri alma ve çatallama içeren zaman çizelgesi, kalıcı hafıza, bildirim ve uzaktan onay, hedef olarak uzak makineler, skill ve hook'lar, yerleşik değerlendirme seti | Bu sırayla, birer birer eklenir | Başlanmadı |

## 2. aşamanın kullanımı

CLI oturumları varsayılan olarak kaydeder. Bulunduğunuz dizindeki son oturuma
`yular --continue` ile, id'nin tek bir oturumu belirleyen başlangıcı ya da
sonuyla `yular --resume ID` üzerinden dönülür. `yular sessions [--all]`
oturumları listeler. `--ephemeral` geçmişi yalnızca bellekte tutar.
Ctrl-C turu keser; ikinci Ctrl-C doğrudan çıkar.

Onay sorularında `y`, `n` ve oturum ya da proje için numaralı hatırlama
seçenekleri vardır. Kullanıcının kuralları yapılandırma dizinindeki
`permissions.toml` dosyasında, deponun kısıtlamaları `.yular/permissions.toml`
dosyasında tutulur. Depo kuralları izin veremez. Örneğin `[[rule]]` altında
`effect = "deny"`, `tool = "write"` ve `path = "secrets/**"` yazmak o yolun
altına yazmayı reddeder. Hatırlanan proje izinleri veri dizininde, projenin
dışında tutulur. Kontroller izin verilen komutları yalıtmaz ve komutların
eriştiği yolları incelemez; eşleştirme kuralları ile açık kalan sınırlar
[izin crate'inin belgelerinde](../crates/yular-permissions/src/lib.rs) anlatılır.
Kabuk alt sürecinin ortamından `ANTHROPIC_API_KEY` ve `OPENAI_API_KEY` çıkarılır.

Yeni oturumlar kullanıcının `AGENTS.md` dosyasını ve proje kökünden çalışma
dizinine kadar her dizinin `AGENTS.md` dosyasını (yoksa `CLAUDE.md`) boyut
sınırları içinde okur. Devam edilen oturumda kayıtlı sistem istemi korunur.
Konumlar, örnekler ve kesme ayrıntıları [README'de](../README.tr.md) yer alır.

## Tasarım taahhütleri

- **Çekirdek hiçbir arayüzü tanımaz.** Olay yayınlar ve komut alır; her arayüz
  aynı protokolün istemcisidir.
- **Alt ajanlar modelini her zaman açıkça belirtir.** Hiçbir şey sessizce en
  pahalı modeli devralmaz.
- **Desteklenen kimlik doğrulama varsayılan olarak kalır.** Anthropic için
  desteklenen yol API anahtarıdır; ChatGPT girişi OpenAI'ın üçüncü taraf
  uygulamalar için belgelediği akışı izler. İsteğe bağlı Claude abonelik yolu,
  hesap, kullanılabilirlik ve ücretlendirme riskleri CLI'da ve iki README sürümünde
  açıklanan, Anthropic tarafından onaylanmayan açık bir istisnadır.
- **Telemetri yok.**
