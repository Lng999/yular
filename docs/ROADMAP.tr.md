# Yol haritası

[English](ROADMAP.md) · **Türkçe**

Plan, aşamalar dizisidir. Her aşama somut bir kontrolle biter. Baştan sona
geçerli kural şudur: yular mümkün olan en erken noktada kendi geliştirmesinde
kullanılır; bir aşamanın çıktısı çalışmaya yetecek kadar iyi değilse sıradaki
aşama başlamaz.

İlk açık sürüm olan v0.1, 0-5 arası aşamaları kapsar.

| Aşama | Ne yapılır | Bitti ölçütü |
|---|---|---|
| **0. Hazırlık** | Depo, lisanslar, çalışma alanı iskeleti, üç platformda CI | Çalışma alanı macOS, Linux ve Windows'ta derlenir, testler geçer |
| **1. En küçük çalışan döngü** | Streaming sağlayıcı istemcileri, ajan döngüsü, dört araç (oku, yaz, düzenle, kabuk), düz terminal çıktısı | Küçük bir depoda verilen hatayı bulup düzeltir |
| **2. Çekirdek mimari** | Çekirdek–arayüz protokolü, oturum deposu, izin sistemi, çalışan ajanı durdurma, proje talimat dosyaları | Kapatılan oturum kaldığı yerden devam eder; çekirdek arayüz olmadan test edilir |
| **3. Terminal arayüzü** | Akışlı çıktı, izin diyalogları, fark görünümü, oturum listesi, betiklenebilir etkileşimsiz mod | Günlük işte kullanılacak kadar iyidir |
| **4. Sağlamlık** | Bağlam sıkıştırma, prompt cache, canlı maliyet göstergesi, hata kurtarma, arka plan süreçleri, sandbox, MCP istemcisi | Birkaç saatlik oturum çökmez ve bağlamını kaybetmez |
| **5. İlk açık sürüm (v0.1)** | Belgeler, sürüm derlemeleri, tek komutla kurulum | Yeni biri tek komutla kurup kullanır |
| **6. Masaüstü uygulaması** | Çekirdeğin gömülü olduğu Tauri kabuğu: sohbet, fark görüntüleyici, oturum sekmeleri | Aynı oturum iki arayüzden de tutarlı açılır |
| **7. Çoklu model ve alt ajanlar** | Başka sağlayıcılar, yedek zincirler, ayrı worktree'lerde alt ajanlar, model yönlendirme tablosu, bütçeler, çekirdeği başka makinede çalıştırma | Güçlü model planlar, ucuz model uygular, maliyet dökümü görünür |
| **8. Temelin ötesi** | Geri alma ve çatallama içeren zaman çizelgesi, kalıcı hafıza, bildirim ve uzaktan onay, hedef olarak uzak makineler, skill ve hook'lar, yerleşik değerlendirme seti | Bu sırayla, birer birer eklenir |

## Tasarım taahhütleri

- **Çekirdek hiçbir arayüzü tanımaz.** Olay yayınlar ve komut alır; her arayüz
  aynı protokolün istemcisidir.
- **Alt ajanlar modelini her zaman açıkça belirtir.** Hiçbir şey sessizce en
  pahalı modeli devralmaz.
- **Kimlik doğrulama yalnızca sağlayıcının resmi olarak desteklediği akışları
  kullanır.** API anahtarı her zaman çalışır; hesapla giriş, yalnızca sağlayıcı
  üçüncü taraf araçlara izin veriyorsa eklenir.
- **Telemetri yok.**
