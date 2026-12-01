# yular

[English](README.md) · **Türkçe**

Rust ile yazılan açık kaynak bir ajan harness'ı: tek bir çekirdek motor, üstünde
terminal arayüzü ve masaüstü uygulaması.

*Yular*, atı yönlendirmek için başına takılan koşum parçasıdır. Harness da bir
dil modeli için aynı işi görür: modele araç, hafıza ve sınır verir, onu göreve
odaklı tutar.

> **Durum: [yol haritasının](docs/ROADMAP.tr.md) 1. aşaması tamamlandı.**
> `yular` komutu bir modeli dört araçla döngü içinde çalıştırıyor.
> 30.11.2026'da ilk kez canlı bir modelle, macOS'te, ChatGPT aboneliğiyle
> giriş yapılarak çalıştı: üç adımlık gerçek bir görevde bir dosyayı okudu,
> hatayı buldu, `edit` ile düzeltti, testi `shell` ile çalıştırdı ve sonucu
> bildirdi. **Canlı olarak henüz denenmeyenler:** Anthropic API'si, OpenAI'ın
> API anahtarıyla kullanımı ve Linux ya da Windows'ta herhangi bir canlı
> çalıştırma. Bunlar yalnızca yerel sahte sunuculara karşı yapılan testlerle
> sınanıyor. **Henüz sandbox yok**: araç çağrıları sizin kullanıcı
> yetkilerinizle çalışır ([Güvenlik notları](#güvenlik-notları) bölümüne
> bakın).

## Bugün neler çalışıyor

- **API anahtarıyla iki sağlayıcı:** Anthropic (Messages API) ve OpenAI
  (Responses API); ikisi de yanıtı akış hâlinde alır.
- **ChatGPT aboneliğiyle OpenAI:** API anahtarı yerine ChatGPT Plus ya da Pro
  hesabınızla giriş yapabilirsiniz ([aşağıya bakın](#api-anahtarı-yerine-chatgpt-aboneliği)).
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

`yular` komutunu `PATH` üzerinden her dizinde kullanabilmek için klonladığınız
depodan kurun:

```sh
cargo install --path crates/yular-cli
```

Bu komut programı sürüm modunda derler ve Cargo'nun bin dizinine koyar
(`~/.cargo/bin`, Windows'ta `%USERPROFILE%\.cargo\bin`); rustup bu dizini
`PATH`'inize ekler. `git pull` sonrasında güncellemek için aynı komutu
yeniden çalıştırın.

### Ortam değişkenleri

| Değişken | Anlamı |
|---|---|
| `ANTHROPIC_API_KEY` | Anthropic API anahtarı |
| `OPENAI_API_KEY` | OpenAI API anahtarı |
| `ANTHROPIC_BASE_URL` | `https://api.anthropic.com` yerine kullanılacak başka bir sunucu, örneğin bir proxy |
| `OPENAI_BASE_URL` | `https://api.openai.com` yerine kullanılacak başka bir sunucu; sonda `/v1` olması sorun değil |

`--provider` verilmezse yular, `ANTHROPIC_API_KEY` tanımlıysa Anthropic'i,
`OPENAI_API_KEY` tanımlıysa OpenAI'ı, hiçbiri yoksa kayıtlı ChatGPT girişiyle
OpenAI'ı kullanır. yular hiçbir anahtarı yazdırmaz; bir sunucu anahtarı hata
mesajında geri gönderse bile onu mesajdan çıkarır.

### Seçenekler

| Seçenek | Anlamı |
|---|---|
| `PROMPT` ya da `-p, --prompt PROMPT` | Yalnızca bu istemi çalıştırıp çıkar. Verilmezse yular, `/exit` yazılana ya da girdi bitene kadar istemleri satır satır okur |
| `--provider anthropic\|openai` | Kullanılacak sağlayıcı |
| `--model ID` | Kullanılacak model. Varsayılanlar: Anthropic için `claude-opus-5-5`, API anahtarıyla OpenAI için `gpt-6.2-astra`, ChatGPT girişiyle OpenAI için `gpt-6.2-sol` |
| `-y, --yes` | Hiç sormadan bütün araç çağrılarına izin verir |
| `--max-steps N` | Tek bir istemin yol açabileceği en fazla model çağrısı (varsayılan 50) |
| `-C, --cwd DIR` | Çalışılacak dizin (varsayılan: bulunduğunuz dizin) |

Modelin yanıtı standart çıktıya; ilerleme satırları, sorular, token sayısı ve
hatalar standart hataya yazılır. Son istem yanıtlandıysa çıkış kodu 0'dır;
istem başarısız olduysa ya da yular başlayamadıysa 0'dan farklıdır.

### Komutlar

| Komut | Anlamı |
|---|---|
| `yular login openai` | ChatGPT aboneliğinizi kullanmak için ChatGPT ile giriş yapar |
| `yular logout openai` | Çıkış yapar: kayıtlı token'ları iptal edip siler |
| `yular logout openai --forget` | yular'ın hesabınızdaki kaydını da unutur |
| `yular auth` | Hangi kimlik bilgilerinin hazır olduğunu, hiçbir gizli bilgiyi göstermeden listeler |

### API anahtarı yerine ChatGPT aboneliği

OpenAI API anahtarı yerine ChatGPT Plus ya da Pro hesabınızla giriş
yapabilirsiniz. yular bunun için OpenAI'ın açık kaynak ve yerelde çalışan
uygulamalar için belgelediği "Sign in with ChatGPT" akışını kullanır
([OpenAI'ın belgeleri](https://developers.openai.com/siwc/token-sharing-open-source));
OpenAI bu akışı önizleme (preview) olarak tanımlıyor. Bu yolla yapılan
istekler bir API hesabından değil, ChatGPT aboneliğinizin kullanım
sınırlarından düşer. Bu kullanımı
[ChatGPT ayarları → Kullanım](https://chatgpt.com/settings/usage) sayfasında
görebilir, sınırlayabilir ya da yular'ın bağlantısını kesebilirsiniz.

```sh
yular login openai     # tarayıcıyı açar; giriş yapıp yular'ın aboneliğinizi kullanmasına izin verin
yular auth             # neyin hazır olduğunu gösterir
yular "fix the bug"    # API anahtarı yoksa girişi kullanır
yular logout openai    # token'ları iptal edip siler
```

- **Giriş.** İlk seferde yular kendini hesabınıza `yular` adıyla kaydeder
  (onaylamadan önce adını değiştirebilirsiniz). Ardından tarayıcı
  `127.0.0.1` üzerinde geçici olarak dinleyen yular'a geri döner; bu yüzden
  girişin aynı bilgisayardaki bir tarayıcıda tamamlanması gerekir. Tarayıcı
  kendiliğinden açılmazsa yular açmanız gereken adresi yazdırır.
- **İzin.** Giriş sayfası, yular'ın ChatGPT aboneliğinizi kullanıp
  kullanamayacağını sorar. İzin vermezseniz giriş kaydedilir ama
  kullanılmaz; izin vermek için `yular login openai` komutunu yeniden
  çalıştırın ya da onun yerine `OPENAI_API_KEY` tanımlayın.
- **Hangi kimlik bilgisi kullanılır.** `--provider openai` ile: tanımlıysa
  `OPENAI_API_KEY`, değilse giriş. `--provider` olmadan sırasıyla
  `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, giriş. Giriş kullanıldığında yular
  bunu standart hataya tek satırla yazar.
- **Modeller.** Varsayılan model, OpenAI'ın bu akış için verdiği örneklerdeki
  `gpt-6.2-sol`'dür; yalnızca aboneliğinizin kapsadığı modeller
  kullanılabilir. `OPENAI_BASE_URL` burada geçerli değildir: istekler her
  zaman `https://api.openai.com/v1/responses` adresine gider.
- **Girişin sürmesi.** Erişim token'ları bir saat geçerlidir ve kendiliğinden
  yenilenir. Her yenileme girişi 30 gün daha geçerli kılar. Giriş artık
  yenilenemiyorsa (örneğin 30 gün hiç kullanılmadığında ya da ChatGPT'de
  yular'ın bağlantısını kestiğinizde) yular sizden `yular login openai`
  komutunu yeniden çalıştırmanızı ister.
- **Çıkış.** `yular logout openai` token'ları iptal edip siler, ama yular'ın
  hesabınızdaki kaydını (gizli bir bilgi değildir) saklar; böylece bir
  sonraki girişte yular ikinci kez kaydedilmez. `--forget` bu kaydı da
  siler. yular aynı anda tek bir ChatGPT hesabı tutar; hesap değiştirmek için
  `--forget` ile çıkış yapıp yeniden giriş yapın.

**OpenAI'ın belgelerine göre sınırlar.** Akış bir önizlemedir ve açık kaynak,
yerelde çalışan uygulamalar içindir. Aboneliğini bu yolla yalnızca uygun Plus
ve Pro kullanıcıları kullanabilir. Plus kullanıcıları için beş saatlik kullanım
sınırı, aboneliği kullanan diğer bütün uygulamalarla ortaktır. İstekler akış
hâlinde yapılmalıdır ve OpenAI tarafından saklanmaz; bazı istek seçenekleri
kullanılamaz (örneğin temperature ya da en fazla çıktı uzunluğu; yular bu
yolda bunları göndermez); görsel üretimi, dosya arama ve code interpreter gibi
OpenAI'ın kendi sunucusunda çalışan araçlar kullanılamaz (yular bunları
kullanmıyor); ses ve video girdisi desteklenmez. Ayrıntılar için OpenAI'ın
[önizleme sınırlamaları](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations)
sayfasına bakın.

**Kimlik bilgilerinin saklandığı yer.** yular'ın yapılandırma dizinindeki
`credentials.json` dosyası: Linux'ta `~/.config/yular` (ya da
`$XDG_CONFIG_HOME/yular`), macOS'te `~/Library/Application Support/yular`,
Windows'ta `%APPDATA%\yular`. Tam yolu `yular auth` gösterir. Dosya,
token'ları diğer komut satırı araçlarında olduğu gibi düz metin olarak tutar.
macOS ve Linux'ta dosyayı yalnızca sizin kullanıcınız okuyabilir; Windows'ta
kullanıcı profilinizin izinleriyle korunur. Token'ları işletim sisteminin
anahtar zincirinde (keychain) saklamak sonraki bir aşamada planlanıyor.
Yanındaki `host-id` dosyası, giriş akışının istediği ve bu bilgisayarı
tanımlayan rastgele bir kimliği tutar; gizli bir bilgi değildir.

**Çıktıdaki e-posta adresiniz.** yular hesabın e-posta adresini kısaltarak
gösterir (örneğin `m…@example.com`); ev dizininizdeki yolları da `~` ile
başlatır. Böylece çıktısını bir hata bildirimine yapıştırabilirsiniz. Adresin
tamamı yalnızca kimlik bilgileri dosyasında saklanır.

**Canlı hizmetle yalnızca macOS'te denendi.** 30.11.2026'da yular macOS'te
gerçek bir ChatGPT hesabıyla giriş yaptı ve bu girişle gerçek bir görevi
tamamladı. Linux ve Windows'ta giriş şimdiye kadar yalnızca OpenAI'ın
sunucularını taklit eden yerel sahte sunuculara karşı test edildi.

Claude aboneliğiyle giriş sunulmuyor; Anthropic API anahtarıyla kullanılır.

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

## Güvenlik notları

- **Henüz sandbox yok.** Araç çağrıları sizin kullanıcı yetkilerinizle
  çalışır: `shell` sizin çalıştırabileceğiniz her komutu çalıştırabilir,
  `write` ve `edit` sizin değiştirebileceğiniz her dosyayı değiştirebilir.
- **Kayıtlı giriş düz metin bir dosyadır.** Bir model kandırılırsa (örneğin
  okuduğu bir dosyaya gizlenmiş talimatlarla) yular'ın kendi `read` ve
  `shell` araçları bu dosyayı okuyabilir. Bunun önündeki engel onay
  sorularıdır; bu yüzden güvenmediğiniz içerik üzerinde `--yes`
  kullanmayın.
- **Planlananlar:** girişi işletim sisteminin anahtar zincirinde (keychain)
  saklamak ve araçları bir sandbox içinde çalıştırmak.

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
