# yular

[English](README.md) · **Türkçe**

Rust ile yazılan açık kaynak bir ajan harness'ı: tek bir çekirdek motor, üstünde
terminal arayüzü ve masaüstü uygulaması.

*Yular*, atı yönlendirmek için başına takılan koşum parçasıdır. Harness da bir
dil modeli için aynı işi görür: modele araç, hafıza ve sınır verir, onu göreve
odaklı tutar.

> **Durum: yeni başladı.** Burada henüz kullanılabilir bir şey yok. Depoda
> şimdilik proje iskeleti ve yol haritası bulunuyor.

## Ne olacak

- **Tek çekirdek, birden fazla arayüz.** Ajan döngüsü, araçlar, izinler ve
  oturumlar hiçbir arayüzü tanımayan bir çekirdekte yaşar. Terminal arayüzü ve
  masaüstü uygulaması, çekirdekle tek bir protokol üzerinden konuşan ince
  istemcilerdir; terminalde başlatılan oturuma uygulamadan devam edilebilir.
- **Çoklu sağlayıcı.** Önce Anthropic ve OpenAI, ortak bir arayüzün arkasında.
- **Çoklu platform.** macOS, Linux ve Windows; üçü de CI'da test edilir.
- **Tek binary.** Kurulacak ayrı bir çalışma ortamı yok.
- **İki dilli.** Arayüz ve belgeler İngilizce ve Türkçe.
- **Elindekilerle uyumlu.** `AGENTS.md` ve `CLAUDE.md` proje talimatlarını
  okur; skill ve hook uyumluluğu planlanıyor.

Yapım sırası için [yol haritasına](docs/ROADMAP.tr.md) bakın.

## Derleme

Güncel bir kararlı [Rust araç zinciri](https://rustup.rs) gerekir.

```sh
git clone https://github.com/Lng999/yular
cd yular
cargo build
cargo test
cargo run -p yular-cli
```

## Yapı

| Crate | Görev |
|---|---|
| `yular-protocol` | Çekirdek ile arayüzlerin paylaştığı olay, komut ve mesaj tipleri |
| `yular-providers` | Model sağlayıcı istemcileri (HTTP + streaming) |
| `yular-tools` | Yerleşik araçlar: oku, yaz, düzenle, kabuk, ara |
| `yular-permissions` | İzin kuralları ve sandbox |
| `yular-store` | Oturum deposu |
| `yular-core` | Ajan döngüsü, oturum durumu, bağlam yönetimi |
| `yular-tui` | Terminal arayüzü |
| `yular-cli` | `yular` komutu |

## Lisans

Tercihinize göre şu iki lisanstan biriyle lisanslanmıştır:

- Apache Lisansı, Sürüm 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT lisansı ([LICENSE-MIT](LICENSE-MIT))

Aksini açıkça belirtmediğiniz sürece, bu projeye dahil edilmek üzere bilerek
gönderdiğiniz her katkı, Apache-2.0 lisansında tanımlandığı şekilde, ek bir
koşul olmaksızın yukarıdaki gibi çift lisanslı sayılır.
