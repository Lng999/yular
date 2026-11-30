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
- **2. aşamaya henüz başlanmadı.**

| Aşama | Ne yapılır | Bitti ölçütü | Durum |
|---|---|---|---|
| **0. Hazırlık** | Depo, lisanslar, çalışma alanı iskeleti, üç platformda CI | Çalışma alanı macOS, Linux ve Windows'ta derlenir, testler geçer | Bitti |
| **1. En küçük çalışan döngü** | Streaming sağlayıcı istemcileri, ajan döngüsü, dört araç (oku, yaz, düzenle, kabuk), düz terminal çıktısı | Küçük bir depoda verilen hatayı bulup düzeltir | Bitti (macOS'te ChatGPT aboneliğiyle canlı kontrol) |
| **2. Çekirdek mimari** | Çekirdek–arayüz protokolü, oturum deposu, izin sistemi, çalışan ajanı durdurma, proje talimat dosyaları | Kapatılan oturum kaldığı yerden devam eder; çekirdek arayüz olmadan test edilir | Başlanmadı |
| **3. Terminal arayüzü** | Akışlı çıktı, izin diyalogları, fark görünümü, oturum listesi, betiklenebilir etkileşimsiz mod | Günlük işte kullanılacak kadar iyidir | Başlanmadı |
| **4. Sağlamlık** | Bağlam sıkıştırma, prompt cache, canlı maliyet göstergesi, hata kurtarma, arka plan süreçleri, sandbox, MCP istemcisi | Birkaç saatlik oturum çökmez ve bağlamını kaybetmez | Başlanmadı |
| **5. İlk açık sürüm (v0.1)** | Belgeler, sürüm derlemeleri, tek komutla kurulum | Yeni biri tek komutla kurup kullanır | Başlanmadı |
| **6. Masaüstü uygulaması** | Çekirdeğin gömülü olduğu Tauri kabuğu: sohbet, fark görüntüleyici, oturum sekmeleri | Aynı oturum iki arayüzden de tutarlı açılır | Başlanmadı |
| **7. Çoklu model ve alt ajanlar** | Başka sağlayıcılar, yedek zincirler, ayrı worktree'lerde alt ajanlar, model yönlendirme tablosu, bütçeler, çekirdeği başka makinede çalıştırma | Güçlü model planlar, ucuz model uygular, maliyet dökümü görünür | Başlanmadı |
| **8. Temelin ötesi** | Geri alma ve çatallama içeren zaman çizelgesi, kalıcı hafıza, bildirim ve uzaktan onay, hedef olarak uzak makineler, skill ve hook'lar, yerleşik değerlendirme seti | Bu sırayla, birer birer eklenir | Başlanmadı |

## Tasarım taahhütleri

- **Çekirdek hiçbir arayüzü tanımaz.** Olay yayınlar ve komut alır; her arayüz
  aynı protokolün istemcisidir.
- **Alt ajanlar modelini her zaman açıkça belirtir.** Hiçbir şey sessizce en
  pahalı modeli devralmaz.
- **Kimlik doğrulama yalnızca sağlayıcının resmi olarak desteklediği akışları
  kullanır.** API anahtarı her zaman çalışır; hesapla giriş, yalnızca sağlayıcı
  üçüncü taraf araçlara izin veriyorsa eklenir.
- **Telemetri yok.**
