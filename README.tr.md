# yular

[English](README.md) · **Türkçe**

Rust ile yazılan açık kaynak bir ajan harness'ı: tek bir çekirdek motor, üstünde
terminal arayüzü ve masaüstü uygulaması.

*Yular*, atı yönlendirmek için başına takılan koşum parçasıdır. Harness da bir
dil modeli için aynı işi görür: modele araç, hafıza ve sınır verir, onu göreve
odaklı tutar.

> **2. aşama uygulandı.** Satır tabanlı CLI artık kayıtlı geçmişi, izin
> kararlarını, kesmeyi ve proje talimatlarını yöneten bir oturum aktörü
> kullanıyor. Testler çekirdeği arayüz olmadan sınayıp yerel sahte sağlayıcılara
> karşı ayrı CLI süreçleri arasında oturumu devam ettiriyor. Bu değişiklik
> macOS'te kontrol edildi; Linux ve Windows için CI doğrulaması bekleniyor.
> Bu aşamada canlı model ya da gerçek giriş kullanılmadı. Henüz sandbox yok.

## Bugün neler çalışıyor

- **API anahtarıyla iki sağlayıcı:** Anthropic (Messages API) ve OpenAI
  (Responses API); ikisi de yanıtı akış hâlinde alır.
- **ChatGPT aboneliğiyle OpenAI:** API anahtarı yerine ChatGPT Plus ya da Pro
  hesabınızla giriş yapabilirsiniz ([aşağıya bakın](#api-anahtarı-yerine-chatgpt-aboneliği)).
- **Claude Pro / Max ile giriş (Anthropic tarafından onaylanmıyor):**
  `yular login anthropic` isteğe bağlı abonelik yolunu açar
  ([riskler ve sınırlar aşağıda](#claude-aboneliğiyle-kullanım-anthropic-tarafından-onaylanmıyor)).
- **Dört araç:** dosya okuma (`read`), dosya yazma (`write`), dosyanın bir
  kısmını değiştirme (`edit`) ve komut çalıştırma (`shell`; macOS ve Linux'ta
  bash ya da sh, Windows'ta PowerShell).
- **İzin kararları:** proje içindeki okumalar genelde sormadan çalışır; gizli
  bilgi tutabilecek dosyalar, dışarıdaki okumalar, yazmalar ve komutlar onay
  ister. Ret kuralları ve yular'ın korunan dizinleri `--yes` ile de geçerlidir.
  Sorular tek seferlik izin, ret ve kapsamı belli hatırlama seçenekleri sunar.
- **Kayıtlı oturumlar:** her çalıştırma geçmişi kaydeder. Bulunduğunuz dizindeki
  son oturuma dönmek için `--continue`, birini seçmek için `--resume ID`,
  listelemek için `yular sessions` kullanılır. `--ephemeral` geçmişi yalnızca
  bellekte tutar.
- **Proje talimatları:** kullanıcı ve proje `AGENTS.md` dosyaları sistem
  istemine eklenir; proje dizinlerinde bu dosya yoksa `CLAUDE.md` okunur.
- **Kesme:** Ctrl-C turu durdurur ve geride geçerli bir kayıtlı geçmiş bırakır.
- **Tek seferlik ve etkileşimli kullanım:** komuta bir istem verirseniz o işi
  yapıp çıkar; istemsiz başlatırsanız istemleri satır satır yazarsınız.

Tam ekran terminal arayüzü, masaüstü uygulaması, sandbox ve bağlam sıkıştırma
[yol haritasının](docs/ROADMAP.tr.md) sonraki aşamalarında.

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

`--provider` verilmezse yular sırasıyla `ANTHROPIC_API_KEY`,
`OPENAI_API_KEY`, kayıtlı ChatGPT girişi, sonra kayıtlı Claude abonelik girişini
kullanır. Sağlayıcı açıkça seçildiğinde o sağlayıcının API anahtarı girişe göre
önceliklidir. yular anahtarı yazdırmaz; sunucunun hata mesajında geri
vermesi halinde de mesajdan çıkarır.

### Seçenekler

| Seçenek | Anlamı |
|---|---|
| `PROMPT` ya da `-p, --prompt PROMPT` | Yalnızca bu istemi çalıştırıp çıkar. Verilmezse yular, `/exit` yazılana ya da girdi bitene kadar istemleri satır satır okur |
| `--provider anthropic\|openai` | Kullanılacak sağlayıcı |
| `--model ID` | Kullanılacak model. Varsayılanlar: Anthropic için `claude-opus-5-5`, API anahtarıyla OpenAI için `gpt-6.2-astra`, ChatGPT girişiyle OpenAI için `gpt-6.2-sol` |
| `-y, --yes` | Ret kuralları ve korunan yollar dışında sormadan izin verir |
| `-c, --continue` | Bu dizinde en son kullanılan oturuma döner |
| `-r, --resume ID` | En az dört karakterlik, tek bir oturumu belirleyen id başlangıcı ya da sonuyla oturum seçer |
| `--ephemeral` | Oturumu yalnızca bellekte tutar; devam etme seçenekleriyle birlikte kullanılmaz |
| `--max-steps N` | Tek bir istemin yol açabileceği en fazla model çağrısı (varsayılan 50) |
| `-C, --cwd DIR` | Çalışılacak dizin (varsayılan: bulunduğunuz dizin) |
| `--json` | Standart çıktıya metin yerine JSON Lines yazar; bkz. [Betikler için JSON çıktısı](#betikler-için-json-çıktısı) |

Modelin yanıtı standart çıktıya; ilerleme satırları, sorular, token sayısı ve
hatalar standart hataya yazılır. Son istem yanıtlandıysa çıkış kodu 0'dır;
istem başarısız olduysa ya da yular başlayamadıysa 0'dan farklıdır.

### Komutlar

| Komut | Anlamı |
|---|---|
| `yular login openai` | ChatGPT aboneliğinizi kullanmak için ChatGPT ile giriş yapar |
| `yular logout openai` | Çıkış yapar: kayıtlı token'ları iptal edip siler |
| `yular logout openai --forget` | yular'ın hesabınızdaki kaydını da unutur |
| `yular login anthropic` | Anthropic'in onaylamadığı yoldan Claude Pro / Max ile giriş yapar |
| `yular login anthropic --paste-code` | Konsol yönlendirmesini kullanır; yetkilendirme kodu ekrana yansıtılmadan yapıştırılır |
| `yular logout anthropic` | yular'ın Claude token'larını siler; sunucu tarafında iptal sunulmaz |
| `yular auth` | Hangi kimlik bilgilerinin hazır olduğunu, hiçbir gizli bilgiyi göstermeden listeler |
| `yular sessions [--all]` | Bu dizinin ya da bütün dizinlerin kayıtlı oturumlarını listeler |

### Kayıtlı oturumlar

```sh
yular "başarısız testi incele"
yular --continue "düzeltmeyi uygula"
yular sessions
yular --resume 12ab34cd "testleri çalıştır"
yular sessions --all
```

Liste, en son kullanılan oturumdan başlayarak id'nin son sekiz karakterini,
son kullanımdan beri geçen süreyi, mesaj sayısını ve başlığı gösterir.
`--all` diğer dizinleri de ekler. Oturumlar, yular'ın yerel veri dizinindeki
`sessions.db` SQLite dosyasına kaydedilir: Linux'ta `~/.local/share/yular`
(ya da `$XDG_DATA_HOME/yular`), macOS'te `~/Library/Application Support/yular`,
Windows'ta `%LOCALAPPDATA%\yular`. İstemler, model yanıtları ve araç sonuçları
bu geçmişte yer alır; veritabanını özel bilgi olarak koruyun. `--ephemeral`
oturum veritabanı oluşturmaz.

Devam ederken kayıtlı çalışma dizini, model ve sistem istemi aynen kullanılır;
talimat dosyalarının sonradan değişmesi bunu etkilemez. Açıkça `--model`
verilirse kayıtlı model ve seçilen sağlayıcı güncellenir; aksi hâlde kayıtlı
sağlayıcı kullanılmalıdır. Başka bir süreç aynı oturuma yazmışsa tur başarısız
olur ve oturumu yeniden açmanız istenir; geçmişler hiçbir zaman birleştirilmez.
Her mesaj yazımı oturumun revizyonunu kontrol eder; eski geçmişle yazmaya
çalışan ikinci süreç, bekleyen girdiyi değiştirmeye çalıştığında da reddedilir.

### İzin kuralları ve onay seçenekleri

Yular, yapılandırma dizinindeki (`credentials.json` ile aynı yerdeki)
`permissions.toml` dosyasını ve proje kökündeki `.yular/permissions.toml`
dosyasını okur. Proje kökü, içinde `.git` girdisi bulunan en yakın üst
dizindir; böyle bir dizin yoksa çalışma dizinidir.

Kurallar TOML `[[rule]]` tablolarıdır. `effect` alanı `"allow"`, `"ask"` ya da
`"deny"` olur; `tool` isteğe bağlıdır. Bir kuralda tek hedef bulunabilir:
komutun tamamı için `command`, basit komut öneki için `command_prefix` ya da
proje köküne göre dosya kalıbı için `path`. Mutlak yollar ve `~/` de
desteklenir. Örneğin:

```toml
[[rule]]
effect = "deny"
tool = "write"
path = "secrets/**"
```

Deponun kendi dosyası yalnızca kısıtlama getirebilir; izin veren kuralları
uyarıyla yok sayılır. Hatalı bir dosya, ret kuralının sessizce atlanması yerine
başlatmayı durdurur. Dosya araçlarında önce korunan yapılandırma ve veri
yolları, sonra ret kuralları, `--yes`, sorma kuralları, hatırlanan/kullanıcıya
ait izinler ve varsayılanlar uygulanır. Proje içindeki okumalar varsayılan
olarak serbesttir; `.env` ve `*.key` gibi adlar onay ister. Diğer erişimler
de sorulur.

Soruda `y` bir kez izin verir. Numaralı her seçenek, neyin hangi kapsamda
hatırlanacağını açıkça gösterir. `n` reddeder; başka bir metin yazarsanız
çağrı reddedilir ve metniniz gerekçe olarak modele iletilir. Eski `a` yanıtı
artık izin vermez. Proje için seçimler veri dizininde,
`grants/<proje-özeti>.toml` altında, projenin dışında tutulur. Oturumluk
seçimler aktör kapanınca biter. Seçim kaydedilemezse uyarı çıkar ama o çağrıya
yine izin verilir. Standart girdi terminal değilse sorular reddedilir ve
modele, kullanıcının `--yes` ile yeniden çalıştırması gerektiği bildirilir.

Bu kurallar sandbox değildir. İzin verilen bir komut korunan dosyaları
okuyabilir, ağa çıkabilir, derleme betikleri çalıştırabilir veya dosyaları
değiştirebilir; dosya kuralları kabuk komutunun içeriğini incelemez. Komut
önekiyle yazılan retler farklı yazımları, birleşik komutları, sarmalayıcıları
ya da takma adları kapsamaz. Kontrolden sonraki dosya değişiklikleri, sabit
bağlantılar ve Unicode normalizasyon farkları da koruma kapsamında değildir.
Karar sırası, eşleştirme ayrıntıları ve sınırlar için
[izin crate'inin belgelerine](crates/yular-permissions/src/lib.rs) bakın.

### Proje talimatları

Yeni sistem istemine varsayılan talimatlardan sonra önce yular'ın
yapılandırma dizinindeki `AGENTS.md`, ardından proje kökünden çalışma
dizinine kadar her dizinin `AGENTS.md` dosyası eklenir. Bir proje dizininde
`AGENTS.md` yoksa `CLAUDE.md` kullanılır. Kullanıcı düzeyinde `CLAUDE.md`
okunmaz. Her dosyanın yolu içerikten önce belirtilir. CLI, yüklenen
dosyaları ve uyarıları açılışta bir kez gösterir.

Her dosyanın ilk 64 KiB'ı alınır ve kesildiyse not düşülür; bölümün tamamı
256 KiB ile sınırlıdır. Geçersiz UTF-8 içeren dosyalar uyarıyla atlanır.
Talimatlar içeriktir; izin kararlarını değiştiremez. Devam edilen oturumda
dosyalar yeniden okunmaz, kayıtlı sistem istemi kullanılır.

### Çalışmayı kesme

Tur sürerken Ctrl-C onu iptal eder. Modelin yarım yanıtı atılır; çalışan araç
iptal temizliğini tamamlar ve bekleyen çağrılara iptal sonucu yazılır.
Etkileşimli kullanımda sonra yeni bir mesaj girebilirsiniz. Tur bitmeden
ikinci Ctrl-C temizliğin bitmesini en fazla bir saniye bekleyip 130 koduyla
çıkar; boşta istem beklerken Ctrl-C de çıkar.
Zorla çıkış, çalışan aracın temizliği bitirdiğini garanti edemez. Başarılı,
başarısız ve kesilmiş turların hepsinde kullanım özeti yazdırılır.

### Betikler için JSON çıktısı

`--json` verildiğinde standart çıktıya metin yerine satır başına bir JSON
nesnesi yazılır; böylece başka programlar yular'ı yönetebilir. Tek istemle
(`yular --json "İSTEM"` ya da `yular --json -p İSTEM`) ve istemsiz, standart
girdinin her satırı bir istem olacak şekilde çalışır. Komutlarla birlikte
kullanılamaz.

İlk satır oturumu tanıtır: `type` değeri `"session"`, ardından
`protocol_version`, `session_id`, `provider`, `model`, `cwd`, `resumed`,
`message_count` ve `warnings` (kurulum uyarıları, yoksa boş liste). Bu satır
her çalıştırmada bir kez yazılır. Sonraki her satır, oturum protokolünün bir
olayıdır ve olduğu gibi aktarılır: `session_id`, `seq` (1'den başlar, her
olayda tam 1 artar) ve `event`. `event` içindeki `type` şunlardan biridir:
`turn_started`, `text_delta`, `reasoning_delta`, `tool_call_requested`,
`approval_requested`, `approval_resolved`, `tool_call_started`,
`tool_call_finished`, `step_finished`, `turn_finished`, `turn_failed`,
`turn_interrupted`, `command_rejected` ve `warning`. Hiçbir olay atlanmaz. Bir
tur `turn_finished`, `turn_failed` ya da `turn_interrupted` ile biter.

Standart girdiden iki istem verilen bir çalıştırma, uçtan uca testlerden
(`cwd` kısaltıldı):

```
{"type":"session","protocol_version":1,"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","provider":"anthropic","model":"claude-opus-5-5","cwd":"/home/me/project","resumed":false,"message_count":0,"warnings":[]}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":1,"event":{"type":"turn_started","turn":1}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":2,"event":{"type":"text_delta","text":"first answer"}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":3,"event":{"type":"step_finished","usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":4,"event":{"type":"turn_finished","turn":1,"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0},"steps":1}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":5,"event":{"type":"turn_started","turn":2}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":6,"event":{"type":"text_delta","text":"second answer"}}
...
```

İnsanlar için yazılan ilerleme satırları (araç çağrıları, token sayıları,
yüklenen talimatlar, karşılama satırı ve `> ` istemi) yazdırılmaz; aynı
bilgiler olaylarda vardır. Standart hata yalnızca hiçbir olayın taşımadığı
hatalar için kullanılır; örneğin oturum açılmadan önce eksik API anahtarı ya da
hatalı izin dosyası. Çıkış kodları ve Ctrl-C davranışı metin çıktısındakiyle
aynıdır.

JSON çıktısı, standart girdi terminal olsa bile hiçbir şey sormaz: onay
gerektiren çağrı reddedilir ve modele, kullanıcının `--yes` ile yeniden
çalıştırması gerektiği bildirilir. Bunu `approval_requested`,
`approval_resolved` ve `denied` durumlu `tool_call_finished` olayları
gösterir. Çağrılara `--yes` ile ya da yular'ın yapılandırma dizinindeki
`permissions.toml` dosyasına yazılan izin kurallarıyla izin verilir.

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

### Claude aboneliğiyle kullanım (Anthropic tarafından onaylanmıyor)

`yular login anthropic`, ayrı bir Claude Pro / Max girişi için tarayıcınızı
açar. Bu yol **Anthropic tarafından onaylanmıyor**. Anthropic'in koşulları
abonelikle girişi kendi uygulamalarıyla sınırlar; yular üzerinden kullanmak
bu koşulları ihlal edebilir ve hesabınızın sınırlandırılmasına veya askıya
alınmasına yol açabilir. Anthropic bu yolu istediği anda engelleyebilir.
İstekler **abonelik limitinden düşmek yerine ücretli ek kullanım olarak
faturalandırılabilir**; incelenen uygulamalar geçerli aboneliklerde bile
faturalandırma biçiminde ret yanıtları bildiriyor. Girişin başarılı olması,
isteklerin nasıl ücretlendirileceğini kanıtlamaz. **Desteklenen yol Anthropic
API anahtarıdır.**

```sh
yular login anthropic
yular auth
yular --provider anthropic "hatayı düzelt"
yular logout anthropic
```

Tarayıcı `http://localhost:54545/callback` adresine döner; yalnızca port
meşgulse başka bir port seçilir. yular kullanılabilen iki geri dönüş adres
ailesini de ayırır. Aynı bilgisayardaki tarayıcıyı kullanın; uzaktaki tarayıcı
için geri dönüş adresinin yönlendirilmesi gerekir. Yerel tarayıcı yoksa veya
geri dönüş kabul edilmiyorsa `yular login anthropic --paste-code` çalıştırın.
Yazdırılan adresi bir tarayıcıda açıp dönen `code#state` değerini yular'a
yapıştırın. Terminal girdisi gizlenir; yapıştırılan değer yazdırılmaz. Bu kip,
yerel dinleyici yerine konsol yönlendirmesini kullanır. `login` ve `logout`
komutlarında sağlayıcı adı zorunludur.

- **Öncelik ve modeller.** `ANTHROPIC_API_KEY` ayarlıysa bu girişten önce
  kullanılır; yular girişten sonra bunu söyler. Abonelikte varsayılan model,
  omp'nin varsayılanını izleyen `claude-opus-5-5`'tir; hesabınızın modele
  erişimi olmalıdır. `ANTHROPIC_BASE_URL` yalnızca API anahtarı yoluna uygulanır.
- **Saklama ve yenileme.** Token'lar yular'ın kendi yapılandırma dizininde,
  ChatGPT kimlik bilgileri dosyasının yanında `anthropic-subscription.json`
  içinde tutulur. Yazma atomiktir; ChatGPT girişinde olduğu gibi macOS/Linux'ta
  dosyayı yalnız sahibi okuyabilir, Windows'ta dizinin izinleri devralınır.
  yular Claude Code'un dosyalarını veya Keychain kimlik bilgilerini hiçbir
  zaman okumaz, kopyalamaz ya da değiştirmez. Süresi dolmak üzere olan token'lar
  süreçler arasında ortak kilitle yenilenir. Geçici yenileme hataları bir
  sonraki istekte tekrar denenir. Yenileme token'ı reddedilirse yeniden
  `yular login anthropic` çalıştırmanız istenir; başka terminaldeki yeni giriş
  çalışan oturumun da devam etmesini sağlar.
- **Çıkış.** Çıkış yular'ın Claude kimlik bilgileri dosyasını tamamen siler;
  bu sağlayıcıda `--forget` aynı etkiye sahiptir. İki referans akış da bir
  iptal uç noktası vermediğinden yular sunucu tarafında iptal yapıldığını
  iddia etmez.
- **İstek uyumluluğu.** Bu yol referans istemcilerin başlıklarını ve başa
  bir kimlik bloğu ekler; araç adlarını yalnızca aktarım sırasında eşler.
  yular'ın sistem isteminin tamamı ve `AGENTS.md` / `CLAUDE.md` talimatları
  değiştirilmeden bu bloktan sonra gelir. API anahtarı yolunun mevcut istek
  biçimi korunur.

**Canlı hizmetle denenmedi.** Claude ile giriş, token yenileme, model isteği,
kullanım sorgusu veya faturalandırma kontrolü yapılmadı. Yerel sahte sunucu
testleri tarayıcı gidiş dönüşünü, saklamayı, eşzamanlı yenilemeyi, çıkışı,
istek biçimini, API anahtarı önceliğini ve hata mesajlarını kapsar. Kontroller
macOS'te çalıştırıldı; Linux ve Windows'ta çalıştırma henüz doğrulanmadı.
Gerçek hizmetin kabulü, model erişimi ve kullanımın abonelik limitine mi yoksa
ücretli ek kullanıma mı yansıyacağı doğrulanmadı.

### Örnek oturum

```text
$ yular "fix the bug in math_utils.py"
I'll look at the file first.
* read math_utils.py
  done
Allow edit math_utils.py? [y]es / [1] Allow `edit` on this file for this session / [2] Allow `edit` on any file in this project for this session / [3] Always allow `edit` on any file in this project / [n]o: y
* edit math_utils.py
  done
Fixed: `add` now returns a + b.
tokens: 230 input, 300 cached, 62 output
```

Bu örnek, olaylarla çalışan satır arayüzünü gösterir; metin ve sayılar modelin
yanıtına göre değişir. Arayüz şimdilik yalnızca İngilizcedir.

## Güvenlik notları

- Araçlar sizin kullanıcı yetkilerinizle çalışır. Onay vermek, etkileri sınırlamaz.
- Yular'ın yapılandırma ve veri dosyalarına doğrudan okuma/yazma erişimi izin
  motoruyla korunur. İzin verilen bir kabuk komutu bu dosyalara, düz metin
  giriş token'larına ve kayıtlı konuşmalara yine erişebilir.
- `shell` alt sürecinin ortamından `ANTHROPIC_API_KEY` ve `OPENAI_API_KEY`
  çıkarılır; `env` gibi komutlar bu değişkenleri modele aktaramaz. Miras
  alınan diğer gizli bilgiler ve dosyalar yalıtılmaz.
- İşletim sisteminin anahtarlığında saklama ve sandbox sonraki aşamalardadır.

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
  okuyor; skill ve hook uyumluluğu da planlanıyor.

Yapım sırası için [yol haritasına](docs/ROADMAP.tr.md) bakın.

## Yapı

| Crate | Görev |
|---|---|
| `yular-protocol` | Çekirdek ile arayüzlerin paylaştığı olay, komut ve mesaj tipleri |
| `yular-providers` | Model sağlayıcı istemcileri (HTTP + streaming) |
| `yular-tools` | Yerleşik araçlar: oku, yaz, düzenle, kabuk (arama planlanıyor) |
| `yular-permissions` | İzin kararları ve hatırlanan seçimler (sandbox yok) |
| `yular-store` | SQLite ve bellek içi oturum deposu |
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
