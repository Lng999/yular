# yular

[English](README.md) · **Türkçe**

Rust ile yazılan açık kaynak bir ajan harness'ı: tek bir çekirdek motor, üstünde
terminal arayüzü ve masaüstü uygulaması.

*Yular*, atı yönlendirmek için başına takılan koşum parçasıdır. Harness da bir
dil modeli için aynı işi görür: modele araç, hafıza ve sınır verir, onu göreve
odaklı tutar.

> **Durum: [yol haritasının](docs/ROADMAP.tr.md) 1. aşaması uygulandı.**
> `yular` komutu bir modeli dört araçla döngü içinde çalıştırabiliyor. Ancak
> şimdiye kadar yalnızca sağlayıcı API'lerini taklit eden yerel sahte
> sunuculara karşı test edildi; **canlı Anthropic ve OpenAI API'leriyle henüz
> denenmedi**. Gerçek bir API'ye bağladığınızda pürüzler çıkabilir. Ayrıca
> **henüz sandbox yok**: araç çağrıları sizin kullanıcı yetkilerinizle çalışır.

## Bugün neler çalışıyor

- **API anahtarıyla iki sağlayıcı:** Anthropic (Messages API) ve OpenAI
  (Responses API); ikisi de yanıtı akış hâlinde alır.
- **Dört araç:** dosya okuma (`read`), dosya yazma (`write`), dosyanın bir
  kısmını değiştirme (`edit`) ve komut çalıştırma (`shell`; macOS ve Linux'ta
  bash ya da sh, Windows'ta PowerShell).
- **Onay soruları:** `read` sormadan çalışır. `write`, `edit` ve `shell`
  çağrılarının her biri için önce size sorulur; `--yes` verirseniz sorulmaz.
  Standart girdi bir terminal değilse (örneğin bir pipe ya da betik içinde)
  soruyu yanıtlayacak kimse olmadığından bu çağrılar reddedilir ve modele
  nedeni bildirilir.
- **Tek seferlik ve etkileşimli kullanım:** komuta bir istem verirseniz o işi
  yapıp çıkar; istemsiz başlatırsanız istemleri satır satır yazarsınız.

Henüz olmayanlar: kaydedilen oturumlar, tam ekran terminal arayüzü, masaüstü
uygulaması, proje talimat dosyaları ve [yol haritasındaki](docs/ROADMAP.tr.md)
diğer her şey.

## Derleme ve çalıştırma

Güncel bir kararlı [Rust araç zinciri](https://rustup.rs) gerekir. yular henüz
hiçbir yerde yayımlanmadığı için kaynaktan derlenir:

```sh
git clone https://github.com/Lng999/yular
cd yular
cargo build --release
cargo test
```

Derlenen program `target/release/yular` konumundadır. Kaynak ağacından
doğrudan `cargo run -p yular-cli -- <seçenekler>` ile de çalıştırabilirsiniz.

### Ortam değişkenleri

| Değişken | Anlamı |
|---|---|
| `ANTHROPIC_API_KEY` | Anthropic API anahtarı |
| `OPENAI_API_KEY` | OpenAI API anahtarı |
| `ANTHROPIC_BASE_URL` | `https://api.anthropic.com` yerine kullanılacak başka bir sunucu, örneğin bir proxy |
| `OPENAI_BASE_URL` | `https://api.openai.com` yerine kullanılacak başka bir sunucu; sonda `/v1` olması sorun değil |

`--provider` verilmezse yular, `ANTHROPIC_API_KEY` tanımlıysa Anthropic'i,
değilse OpenAI'ı kullanır. yular anahtarı hiçbir zaman yazdırmaz; bir sunucu
anahtarı hata mesajında geri gönderse bile onu mesajdan çıkarır.

### Seçenekler

| Seçenek | Anlamı |
|---|---|
| `PROMPT` ya da `-p, --prompt PROMPT` | Yalnızca bu istemi çalıştırıp çıkar. Verilmezse yular, `/exit` yazılana ya da girdi bitene kadar istemleri satır satır okur |
| `--provider anthropic\|openai` | Kullanılacak sağlayıcı |
| `--model ID` | Kullanılacak model. Varsayılanlar: Anthropic için `claude-opus-5-5`, OpenAI için `gpt-6.2-astra` |
| `-y, --yes` | Hiç sormadan bütün araç çağrılarına izin verir |
| `--max-steps N` | Tek bir istemin yol açabileceği en fazla model çağrısı (varsayılan 50) |
| `-C, --cwd DIR` | Çalışılacak dizin (varsayılan: bulunduğunuz dizin) |

Modelin yanıtı standart çıktıya; ilerleme satırları, sorular, token sayısı ve
hatalar standart hataya yazılır. Son istem yanıtlandıysa çıkış kodu 0'dır;
istem başarısız olduysa ya da yular başlayamadıysa 0'dan farklıdır.

### Örnek oturum

```text
$ export ANTHROPIC_API_KEY=...
$ yular "fix the bug in math_utils.py"
I'll look at the file first.
* read math_utils.py
  done
Allow edit math_utils.py? [y]es / [n]o / [a]lways: y
* edit math_utils.py
  done
Allow shell: cat math_utils.py? [y]es / [n]o / [a]lways: y
* shell: cat math_utils.py
  done
Fixed: `add` now returns a + b.
tokens: 270 input, 450 cached, 77 output
```

Bu, uçtan uca testlerin çalıştırdığı görevdir; dolayısıyla modelin satırları
gerçek bir modelden değil, sahte sunucudan gelir. Arayüz şimdilik yalnızca
İngilizce.

Onay sorusunda `y` o çağrıya izin verir, `a` aynı aracın bu oturumdaki sonraki
bütün çağrılarına izin verir, `n` ise reddeder. Bunların dışında yazdığınız her
şey de reddetmek anlamına gelir ve gerekçe olarak modele iletilir; böylece
modele ne yapması gerektiğini aynı cevapta söyleyebilirsiniz.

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
  okuyacak; skill ve hook uyumluluğu da planlanıyor.

Yapım sırası için [yol haritasına](docs/ROADMAP.tr.md) bakın.

## Yapı

| Crate | Görev |
|---|---|
| `yular-protocol` | Çekirdek ile arayüzlerin paylaştığı olay, komut ve mesaj tipleri |
| `yular-providers` | Model sağlayıcı istemcileri (HTTP + streaming) |
| `yular-tools` | Yerleşik araçlar: oku, yaz, düzenle, kabuk (arama planlanıyor) |
| `yular-permissions` | İzin kuralları ve sandbox (başlanmadı) |
| `yular-store` | Oturum deposu (başlanmadı) |
| `yular-core` | Ajan döngüsü, oturum durumu, bağlam yönetimi |
| `yular-tui` | Tam ekran terminal arayüzü (başlanmadı) |
| `yular-cli` | Satır tabanlı sade arayüzüyle `yular` komutu |

## Lisans

Tercihinize göre şu iki lisanstan biriyle lisanslanmıştır:

- Apache Lisansı, Sürüm 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT lisansı ([LICENSE-MIT](LICENSE-MIT))

Aksini açıkça belirtmediğiniz sürece, bu projeye dahil edilmek üzere bilerek
gönderdiğiniz her katkı, Apache-2.0 lisansında tanımlandığı şekilde, ek bir
koşul olmaksızın yukarıdaki gibi çift lisanslı sayılır.
