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
- **MCP sunucuları:** kendi `mcp.toml` dosyanızda listelenen MCP sunucularının
  araçları yerleşik araçların yanında sunulur ve her çağrı önce onay ister
  ([ayrıntılar ve sınırlar aşağıda](#mcp-sunucuları)).
- **Etkileşimli terminal arayüzü:** terminalde yalın `yular` yazmak; girdi
  kutusu, durum çubuğu, slash komutları, onay diyalogları ve oturum seçicisi
  olan, satır içi çalışan bir arayüz açar; arayüz İngilizce ya da Türkçedir
  ([ayrıntılar ve doğrulama durumu aşağıda](#etkileşimli-arayüz)).
- **Tek seferlik, satır ve betik kipleri:** komuta bir istem verirseniz o işi
  yapıp çıkar; girdiyi pipe ile verirseniz her satırı bir istem olarak okur;
  `--json` eklerseniz makine tarafından okunabilir çıktı üretir.
- **Uzun oturumlar:** konuşma model için fazla uzadığında eski kısmı, modelin
  yazdığı bir özetle değiştirilir; bu kendiliğinden ya da `/compact` ile olur
  ve değiştirilen mesajlar veritabanında kalır
  ([ayrıntılar ve sınırlar aşağıda](#uzun-oturumlar-ve-sıkıştırma)).

Masaüstü uygulaması ve sandbox [yol haritasının](docs/ROADMAP.tr.md) sonraki
aşamalarında.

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
yeniden çalıştırın. Bundan sonra terminalde `yular` yazmak
[etkileşimli arayüzü](#etkileşimli-arayüz) açar.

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

### Etkileşimli arayüz

**Ne zaman açılır.** Yalın `yular`, şunların hepsi doğruysa arayüzü açar: alt
komut yok, istem verilmemiş (ne argüman ne `-p`), `--json` yok ve hem standart
girdi hem standart çıktı bir terminal. Aksi hâlde satır kipi ve betik kipi eskisi
gibi çalışır: `yular "…"`, `-p`, pipe ile verilen girdi ve `--json` değişmedi.
Kayıtlı kimlik bilgisi yokken de açılır; içeriden `/login` ile giriş yapılır.

**Düzen.** Arayüz satır içi çalışır: alternatif ekranı kullanmaz, bu yüzden
biten çıktı terminalin normal kaydırma geçmişinde kalır. Açılışta maskotlu
(yularlı küçük bir at kafası) ve sürüm numaralı bir afiş basılır. Çıktının
altında girdi kutusu bulunur; tur sürerken bir de döndürücü, geçen süre ve
`esc to interrupt` ipucu olan bir durum satırı çıkar. En alt satır durum
çubuğudur: solda model, kimlik bilgisi ve dizin (oturum yoksa `no session` ve
dizin), sağda `-y` açıksa `auto-approve`, dil kodu, oturumun token sayıları ve son
bağlam boyutu. Dar terminallerde sağ taraftan önce bağlam boyutu, sonra
token'lar, sonra dil düşer.

`--provider`, `--model`, `-y`, `--continue`, `--resume`, `--ephemeral`, `-C` ve
`--max-steps` komut satırı seçenekleri arayüzün başlangıç oturumuna da uygulanır.

**Slash komutları.** `/` yazmak eşleşen komutların menüsünü açar; bilinmeyen
komutlar bildirilir, ama `/usr/bin/env` gibi bir yolla başlayan metin sıradan
mesaj olarak gönderilir. Oturumu değiştiren komutlar, tur sürerken (önce Esc'e
basın) ya da bir giriş veya başka bir işlem sürerken reddedilir.

| Komut | Takma ad | Ne yapar |
|---|---|---|
| `/help` | | Komutları ve tuşları gösterir |
| `/login [anthropic\|openai]` | | Bir sağlayıcıya giriş yapar; ad verilmezse seçici sorar |
| `/logout [anthropic\|openai] [--forget]` | | Bir sağlayıcıdan çıkış yapar |
| `/status` | | Oturum ve giriş durumunu gösterir |
| `/mcp` | | MCP sunucularını gösterir: her birini araçlarıyla ya da neden başlamadığıyla |
| `/model [id]` | | Modeli gösterir ya da değiştirir |
| `/provider <anthropic\|openai> [model]` | | Oturumu başka bir sağlayıcıya geçirir |
| `/resume [id]` | `/sessions` | Kayıtlı bir oturuma devam eder; id yoksa seçici açılır (`a` tuşu bu dizin ile tüm dizinler arasında geçiş yapar) |
| `/compact` | | Bağlamda yer açmak için konuşmanın eski kısmını özetler ([ayrıntılar](#uzun-oturumlar-ve-sıkıştırma)) |
| `/new` | `/clear` | Yeni bir oturum başlatır |
| `/language [en\|tr]` | `/lang` | Arayüz dilini değiştirir |
| `/exit` | `/quit` | yular'dan çıkar |

`/model` ve `/provider`, çalışan oturumu kapatıp aynı oturumu yeni model ya da
sağlayıcıyla yeniden açar; geçmiş korunur. Model kataloğu yoktur: model kimliğini
elle yazarsınız. Arayüz içinde `/login anthropic` yalnızca tarayıcı yolunu
kullanır; `--paste-code` yolu için arayüzün dışında
`yular login anthropic --paste-code` çalıştırın.

**Tuşlar.**

| Tuş | Ne yapar |
|---|---|
| Enter | Mesajı gönderir. Tur sürerken mesaj kuyruğa alınır ve tur bitince gönderilir |
| Shift+Enter, Alt+Enter, Ctrl+J ya da `\` ve ardından Enter | Yeni satır |
| ↑ / ↓ | Çok satırlı girdide satırlar arasında gezer; en üst ya da en alt satırdayken önceki mesajlara bakar. Slash menüsü açıkken komut seçer |
| Tab | Seçili slash komutunu tamamlar |
| Esc | Süren turu keser ya da `/compact`'i iptal eder; slash menüsünü kapatır; süren giriş ya da çıkışı iptal eder; seçiciden ya da gerekçe kutusundan geri döner |
| Ctrl+C | Girdide metin varsa temizler; yoksa süren turu keser ya da girişi iptal eder. Boşta ve girdi boşken, çıkmak için iki saniye içinde iki kez basılır |
| Ctrl+D | Girdi boşken çıkar; doluyken imlecin üzerindeki karakteri siler |
| Ctrl+L | Ekranı temizleyip yeniden çizer |
| ← → , Home, End, Backspace, Delete | Gezinme ve silme |
| Ctrl+A / Ctrl+E | Satır başı / satır sonu |
| Ctrl+U / Ctrl+K | Satır başına / sonuna kadar siler |
| Ctrl+W | İmlecin solundaki kelimeyi siler |
| Ctrl+← / Ctrl+→ ya da Alt+B / Alt+F | Kelime kelime gezer |

Alışılmış Ctrl+B, Ctrl+F, Ctrl+P, Ctrl+N ve Ctrl+H de çalışır. Bir tur başarısız
olursa ya da kesilirse, kuyrukta bekleyen mesajlar girdi kutusuna geri konur.

**Onay diyaloğu.** Bir araç çağrısı onay istediğinde diyalog girdi kutusunun
yerine geçer; neyin istendiğini, bir önizleme ya da farkı ve şu seçenekleri
gösterir: **Evet** (bir kez), neyin ve hangi kapsamda (bu oturum ya da bu proje)
hatırlanacağını gösteren bir ya da birkaç **Evet, ve hatırla** seçeneği,
**Hayır** ve gerekçenizi yazacağınız bir kutu açan **Hayır, ve yular'a ne
yapacağını söyle** (Enter gönderir, Esc geri döner). Tuşlar: seçmek için ↑ ↓ ya da
Tab, onaylamak için Enter, evet için `y`, hayır için `n`, numaralı seçeneği
seçmek için bir rakam, reddetmek için Esc. Ctrl+C turu keser.

**Dil.** Arayüzün kendi metinleri İngilizce ya da Türkçedir ve İngilizce
başlar. `/language tr` (ya da `/lang tr`; argümansız seçici açılır) dili hemen
değiştirir ve seçimi, yular'ın yapılandırma dizinindeki (`credentials.json` ile
aynı yer) `settings.toml` dosyasına `language = "en"` ya da `language = "tr"`
olarak kaydeder. Satır kipi, `--help` ve sağlayıcı ya da çekirdek kaynaklı hata
metinleri İngilizce kalır.

**Neler doğrulandı.** Arayüzün mantığı ve boyayıcısı birim testleriyle ve teste
özel bir sanal terminalle sınanıyor. Gerçek terminallerde (Windows Terminal,
Warp, macOS ve Linux terminalleri) elle kullanımı henüz doğrulanmadı; canlı bir
modelle arayüz üzerinden çalıştırma da henüz yapılmadı. Bilinen sınırlar: Windows
konsolu yapıştırmayı tuş tuş ilettiği için hızlı tuş patlaması bir sezgiyle ele
alınıyor; pencere genişliği değişince ekranı `Ctrl+L` ile tazeleyin; `│ ─ • …`
gibi karakterleri çift genişlikte çizen terminallerde (bazı CJK yerel ayarları)
alt bölge kayabilir.

### Seçenekler

| Seçenek | Anlamı |
|---|---|
| `PROMPT` ya da `-p, --prompt PROMPT` | Yalnızca bu istemi çalıştırıp çıkar. Verilmezse yular terminalde [etkileşimli arayüzü](#etkileşimli-arayüz) açar; girdi pipe ile verilmişse istemleri satır satır okur |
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
| `yular mcp` | `mcp.toml` dosyasındaki MCP sunucularını başlatır, her birini araçlarıyla ya da neden başlamadığıyla listeler ve kapatır; biri başlamadıysa 1 koduyla çıkar |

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

### MCP sunucuları

yular, modele kendi araçlarının yanında [MCP](https://modelcontextprotocol.io)
(Model Context Protocol) sunucularının araçlarını da sunabilir. Sunucular,
yular'ın yapılandırma dizinindeki (`credentials.json` ve `permissions.toml` ile
aynı yer: Windows'ta `%APPDATA%\yular`, Linux'ta `~/.config/yular`, macOS'te
`~/Library/Application Support/yular`) `mcp.toml` dosyasında listelenir. Bu
dosya yoksa hiçbir şey değişmez. Örneğin:

```toml
[servers.everything]
command = "npx"                     # program; PATH'te aranır (Windows'ta .cmd de)
args = ["-y", "@modelcontextprotocol/server-everything"]
env = { API_TOKEN = "..." }         # isteğe bağlı: sunucunun ortamına eklenir
cwd = "tools"                       # isteğe bağlı: çalışma dizinine göre
enabled = true                      # isteğe bağlı: false, tanımı tutar ama başlatmaz
startup_timeout_secs = 120          # isteğe bağlı, varsayılan 30
tool_timeout_secs = 120             # isteğe bağlı, varsayılan 120
```

Yalnız `command` zorunludur. Sunucu adlarında ASCII harfler, rakamlar, `_` ve
`-` kullanılabilir. Geçerli TOML olmayan bir dosya tek bir uyarıdır ve hiçbir
sunucu başlamaz; bilinmeyen bir anahtar uyarıdır; hatalı bir girdi (`command`
yok, değerin türü yanlış) uyarıyla atlanır. Bunların hiçbiri yular'ı durdurmaz.

**Ne zaman çalışırlar.** Etkin sunucular yular açılırken, ilk oturum
açılmadan önce, hep birlikte başlar; yular beklerken standart hataya
`Starting MCP servers: ...` yazar (`--json` ile yazmaz). Sunucular yular
çalıştıkça çalışır: `/model`, `/provider`, `/resume` ve `/new` aynı sunucuları
kullanır; yular çalışırken dosya yeniden okunmaz, sunucular yeniden başlatılmaz.
Çıkışta sunucular başlattıkları bütün süreçlerle birlikte birkaç saniye içinde
kapatılır. `yular login`, `logout`, `auth` ve `sessions` hiçbir sunucu
başlatmaz. Başlatılamayan ya da el sıkışmasını zamanında bitirmeyen bir sunucu
yalnızca bir uyarıya mal olur: satır kipinde bir ilerleme satırı, `--json`
oturum başlığının `warnings` dizisinde bir girdi, etkileşimli arayüzde bir not.
Oturum o sunucunun araçları olmadan çalışır.

`npx` ile başlatılan bir sunucunun önce indirilmesi gerekebilir; ilk
çalıştırmada bu bir dakikadan uzun sürebilir. Böyle bir sunucuya daha uzun bir
`startup_timeout_secs` verin (örneğin 120); varsayılan 30 saniye el sıkışmayı ve
araç listesini birlikte kapsar.

**Araç adları.** `everything` sunucusunun `echo` aracı modele
`everything__echo` adıyla sunulur (sunucu adı, iki alt çizgi, araç adı). ASCII
harf, rakam, `_` ve `-` dışındaki karakterler `_` olur; 59 karakterden uzun ya
da başka bir adla çakışacak bir ad kısaltılır ve her çalıştırmada aynı kalan 8
haneli bir sonek alır. Kesin adları `/mcp` ve `yular mcp` gösterir.

**Onay.** yular bir MCP aracının ne yapacağını bilemez; bu yüzden her çağrı
sunucuyu, aracı ve argümanlarını göstererek onay ister (`everything: echo
{"message":"hi"}`). Bu çağrılar için "hatırla" seçeneği yoktur. Bir araca
kalıcı izin vermek için yular'ın yapılandırma dizinindeki `permissions.toml`
dosyasına o aracı adıyla anan bir izin kuralı ekleyin:

```toml
[[rule]]
effect = "allow"
tool = "everything__echo"
```

`command`, `command_prefix` ya da `path` içermeyen bir kural, aracının her
çağrısına uyar. `-y` MCP çağrılarına da izin verir. Her araçta olduğu gibi,
projenin `.yular/permissions.toml` dosyasındaki izin kuralları yok sayılır;
ret ve sorma kuralları ise geçerlidir (`effect = "deny"` ve
`tool = "everything__echo"` o araca o projede izin vermez).

**Yalnızca kendi yapılandırmanız.** MCP sunucuları yalnızca yapılandırma
dizininizdeki `mcp.toml` dosyasından okunur, projeden asla. Sunucu
tanımlayabilen bir depo, onu açan herkesin makinesinde, daha hiçbir soru
sorulmadan, kendi seçtiği bir programı yular'a çalıştırtabilirdi. Bir sunucuyu
başlatmak onun komutunu sizin yetkilerinizle çalıştırır; yalnızca güvendiğiniz
programları yapılandırın. Sunucu, yular'ın ortamını `ANTHROPIC_API_KEY` ve
`OPENAI_API_KEY` dışında devralır; bu ikisi `shell` komutlarında olduğu gibi
çıkarılır. Sunucunun ihtiyaç duyduğunu `env` ile verin.

**Güvenilmeyen çıktı.** Bir sunucunun araç açıklamaları, işaretleri ve
sonuçları yular'ın denetlemediği bir programdan gelir ve modele olduğu gibi
ulaşır. Bunlara modelin okuduğu her içerik gibi davranın: modeli
yönlendirmeye çalışabilirler. `readOnlyHint` gibi işaretler hiçbir izin
kararını değiştirmez. Yalnızca metin aktarılır; görüntü, ses ve ikili kaynaklar
kısa bir notla değiştirilir, 30.000 karakterden uzun sonuçlar ortasından
kısaltılır.

**Protokol revizyonları.** yular, `initialize` el sıkışmasıyla başlayan MCP
revizyonlarını konuşur: `2025-11-25`, `2025-06-18`, `2025-03-26` ve
`2024-11-05`; yalnızca stdio üzerinden. El sıkışmayı kaldıran `2026-07-28`
revizyonu desteklenmez: böyle bir sunucu başlayamaz ve hatası uyarıda görünür.
yular sunucuların yalnızca araçlarını kullanır (kaynak, istem, örnekleme ya da
kök yok), araç listesini açılışta bir kez okur ve sonraki değişikliklerini yok
sayar.

**Kontrol.** `yular mcp` yapılandırılmış sunucuları başlatır, her birini
sunucunun kendi adı, sürümü ve araçlarıyla (ya da neden başlamadığıyla)
yazar, kapatır ve bir sunucu başlamadıysa 1 koduyla çıkar. `mcp.toml` yoksa
dosyanın nerede beklendiğini söyler. Etkileşimli arayüzde `/mcp` aynı bilgiyi
çalışan sunucular için gösterir.

**Neler doğrulandı.** Testler yapılandırma dosyasını, başlatılamayan bir
sunucuyu ve kullanılamayan bir yapılandırmayı (gerçek binary ile uçtan uca) ve
aracı modele sunulan, onay istenen, çağrılan ve yanıtlanan bellek içi bir
sunucuyu (oturum başka bir modelle yeniden açıldıktan sonra da) kapsar. Elle,
Windows'ta, `yular mcp` `@modelcontextprotocol/server-everything` sunucusunu
`npx` ile başlattı, 16 aracını listeledi ve kapattı. Henüz canlı bir model
hiçbir MCP aracını çağırmadı; Linux ve macOS'te elle denenmedi.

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
çıkar; boşta istem beklerken Ctrl-C de çıkar. (Bu, satır kipini anlatır;
[etkileşimli arayüzde](#etkileşimli-arayüz) Ctrl+C ve Esc turu keser, boşta ve
girdi boşken Ctrl+C'ye iki kez basmak gerekir.)
Zorla çıkış, çalışan aracın temizliği bitirdiğini garanti edemez. Başarılı,
başarısız ve kesilmiş turların hepsinde kullanım özeti yazdırılır.

### Geçici hatalar

Bir model çağrısı genellikle kendiliğinden geçen bir nedenle başarısız olursa
(HTTP 429 ile istek sınırı; HTTP 500, 502, 503, 504 ya da 529 ile aşırı yüklü
ya da geçici olarak hizmet veremeyen sağlayıcı; kopan bağlantı ya da ağ zaman
aşımı) yular bekleyip aynı çağrıyı yeniden yapar; toplamda en çok 5 deneme.
Beklemeler yaklaşık bir saniyeden başlayıp ikiye katlanır (1, 2, 4 ve 8
saniye; istemciler aynı anda geri dönmesin diye en fazla onda biri kadar
ekleme; hiçbir zaman 30 saniyeden uzun değil). Sağlayıcı ne kadar
beklenmesini istediğini söylerse (`retry-after`) onun yerine o süre kullanılır;
60 saniyeden uzun bir bekleme isterse yular beklemez ve tur, istenen süreyi
mesajında belirterek başarısız olur. Her bekleme duyurulur: satır kipi
standart hataya `retrying in 2s (attempt 3 of 5): <hata>` yazar, etkileşimli
arayüz durum satırında geri sayım gösterir ve dökümde soluk bir not bırakır,
`--json` ise bir `retrying` olayı gönderir. Bekleme sırasında Ctrl-C (ya da
etkileşimli arayüzde Esc) turu her zamanki gibi keser. Yeniden denemeler tek
bir model çağrısının parçasıdır ve `--max-steps` sınırından düşmez.

Yalnız, metninden ya da akıl yürütmesinden hiçbir şey gösterilmeden başarısız
olan çağrı yeniden denenir. Bağlantı bir yanıtın ortasında koparsa tur eskisi
gibi başarısız olur ve yarım yanıt atılır, çünkü ekrana yazılmış metin geri
alınamaz. Reddedilen kimlik bilgileri (401, 403), geçersiz istek (400, 404,
413, 422) ve yular'ın okuyamadığı yanıtlar hiçbir zaman yeniden denenmez.
Modelin bağlam penceresine sığmayacak kadar uzun bir konuşma da yeniden
denenmez; onu [sıkıştırma](#uzun-oturumlar-ve-sıkıştırma) çözer. Tüm denemeler
başarısız olursa tur son hatayla biter ve kaç deneme yapıldığını söyler.

### Uzun oturumlar ve sıkıştırma

Her model çağrısı konuşmanın tamamını gönderir; bu yüzden uzun bir oturum
sonunda modelin bağlam penceresini doldurur ve sağlayıcı isteği fazla uzun
diye reddeder; sonraki her çağrı da aynı şekilde reddedilirdi. yular böyle bir
oturumu *sıkıştırarak* sürdürür: konuşmanın eski kısmı aynı modelin yazdığı bir
özetle değiştirilir, en yeni mesajlar ise kelimesi kelimesine korunur.

**Ne zaman olur.**

- **Elle:** etkileşimli arayüzde, tur sürmüyorken `/compact`. Bu bir tur
  değildir: durum satırında `Konuşma sıkıştırılıyor…` yazar, Esc onu iptal eder
  ve konuşmayı olduğu gibi bırakır, bu sırada yazılan mesajlar kuyruğa alınıp
  sıkıştırmadan sonra gönderilir.
- **Kendiliğinden:** son model çağrısının girdisi, sağlayıcının saydığı
  biçimiyle (önbellekten okunan tokenler dahil) 150.000 tokeni aştığında, bir
  sonraki model çağrısından önce: turun başında ya da iki adımı arasında.
- **Kurtarma için:** sağlayıcı bir isteğin bağlam penceresine sığmadığını
  bildirirse yular bir kez sıkıştırır ve aynı çağrıyı yeniden yapar. Yine
  sığmazsa ya da sıkıştırma başarısız olursa tur, `/compact` çalıştırmanızı ya
  da `/new` ile baştan başlamanızı söyleyen bir hatayla biter. Oturum kilitli
  kalmaz: `/compact` o zaman daha fazlasını özetler; sığmayan şey son mesajlarsa
  onları da.

Satır kipi sıkıştırma başladığında ve bittiğinde birer ilerleme satırı yazar
(`compacted: 124 → 9 messages (tokens: …)`), arayüz bir durum satırı ve soluk
bir not gösterir, `--json` ise [Betikler için JSON çıktısı](#betikler-için-json-çıktısı)
bölümünde anlatılan olayları gönderir. Satır kipinde `/compact` yoktur; bunun
için oturumu `yular --continue` ile arayüzde açın.

**Ne korunur, ne özetlenir.** Korunan kısım konuşmanın yaklaşık son 20.000
tokenidir ve hiçbir araç çağrısını sonucundan ayırmayan bir yerden kesilir;
akıl yürütme blokları ve sağlayıcı verileri dahil, eskisi gibi aynen
gönderilir. Özetten şunları koruması istenir: kullanıcının amacı ve açıkça
verdiği talimatlar ve tercihler, alınan kararlar ve nedenleri, okunan ve
değiştirilen dosyalar ve neyin değiştiği, çalıştırılan komutlar ve önemli
sonuçları, karşılaşılan hatalar, yarım kalan iş ve sıradaki adım. Özet en
başa, modele bunun önceki konuşmanın özeti olduğunu söyleyen bir mesajın içine
konur. Özet çağrısı eski kısmı araçsız, düz metin olarak gönderir. Bu metin
yaklaşık 100.000 tokenden uzunsa önce uzun araç çıktıları kısaltılır, sonra en
eski mesajlar dışarıda bırakılır; sağlayıcı isteği yine de fazla uzun bulursa
istek yarıya indirilip yeniden gönderilir. Özetin tokenleri oturumun toplamına
eklenir (`/status` bunu gösterir), ama hiçbir turun toplamına eklenmez.

**Hiçbir şey silinmez.** Değiştirilen mesajlar, sıkıştırılmış konuşmayı
kaydeden aynı yazma işleminde, aynı oturum veritabanındaki bir arşive
(`archived_messages` tablosu) taşınır. Devam edilen bir oturum sıkıştırılmış
konuşmayla açılır. Arşivi okuyacak bir komut henüz yok.

**Sınırlar.**

- Özet kayıplıdır: dışarıda bıraktığı şey modelin görüşünden çıkar
  (veritabanından değil).
- Boyutlar tahminidir: yular'ın tokenizer'ı yoktur; korunan kısım ve özet
  isteği için token başına yaklaşık dört bayt sayar. Yalnız 150.000 eşiği
  sağlayıcının kendi sayımıyla karşılaştırılır.
- Eşik sabittir, çünkü yular her modelin bağlam penceresini bilmez. 150.000,
  yaygın 200.000 tokenlik pencerelere, yular'ın izin verdiği 32.000 tokenlik
  yanıta da yer bırakarak uyar; daha büyük pencereli modeller gerekenden önce
  sıkıştırılır, daha küçük pencerelerde ise sağlayıcı bir isteği reddettiğinde
  kurtarma devreye girer. Eşiği değiştirecek ya da kendiliğinden sıkıştırmayı
  kapatacak bir seçenek henüz yok.
- Kendiliğinden yapılan bir sıkıştırma girdiyi eşiğin altına indiremezse
  (örneğin sistem istemi ve araç açıklamaları tek başına o kadar büyükse) aynı
  turda tekrarlanmaz.
- Yalnız sahte sağlayıcılara karşı test edildi. yular'ın tanıdığı "fazla uzun"
  hataları Anthropic'in `prompt is too long` (ve daha eski `exceed context
  limit`) mesajı ile `model_context_window_exceeded` durma nedeni, OpenAI'ın
  ise `context_length_exceeded` hata kodudur; hiçbiri canlı servislerde
  tetiklenmedi.

### Betikler için JSON çıktısı

`--json` verildiğinde standart çıktıya metin yerine satır başına bir JSON
nesnesi yazılır; böylece başka programlar yular'ı yönetebilir. Tek istemle
(`yular --json "İSTEM"` ya da `yular --json -p İSTEM`) ve istemsiz, standart
girdinin her satırı bir istem olacak şekilde çalışır. Komutlarla birlikte
kullanılamaz.

İlk satır oturumu tanıtır: `type` değeri `"session"`, ardından
`protocol_version` (şu an `3`), `session_id`, `provider`, `model`, `cwd`,
`resumed`, `message_count` ve `warnings` (başlamayan MCP sunucuları dahil
kurulum uyarıları, yoksa boş liste).
Bu satır her çalıştırmada bir kez yazılır. Sonraki her satır, oturum
protokolünün bir olayıdır ve olduğu gibi aktarılır: `session_id`, `seq` (1'den
başlar, her olayda tam 1 artar) ve `event`. `event` içindeki `type` şunlardan
biridir: `turn_started`, `text_delta`, `reasoning_delta`,
`tool_call_requested`, `approval_requested`, `approval_resolved`,
`tool_call_started`, `tool_call_finished`, `retrying`, `step_finished`,
`turn_finished`, `turn_failed`, `turn_interrupted`, `compaction_started`,
`compaction_finished`, `compaction_failed`, `compaction_interrupted`,
`command_rejected` ve `warning`. Hiçbir olay atlanmaz. Bir tur
`turn_finished`, `turn_failed` ya da `turn_interrupted` ile biter; `retrying`
ve sıkıştırma olayları hiçbir zaman turu bitirmez.

Protokolün 2. sürümü `retrying` olayını ekledi; bu olay
[Geçici hatalar](#geçici-hatalar) bölümünde anlatılan her beklemeden önce
gönderilir: `attempt` az önce başarısız olan deneme (1'den başlar),
`max_attempts` çağrının alabileceği en çok deneme, `delay_ms` sonraki
denemeden önceki bekleme, `error` ise başarısızlığın nedenidir ve
`turn_failed` olayındaki hatayla aynı biçimdedir:

```
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":2,"event":{"type":"retrying","attempt":1,"max_attempts":5,"delay_ms":1042,"error":{"kind":{"type":"overloaded"},"message":"provider overloaded: Overloaded","retry_after_ms":null}}}
```

Protokolün 3. sürümü [sıkıştırmanın](#uzun-oturumlar-ve-sıkıştırma) olaylarını
ekledi. `compaction_started` (`trigger` ve o anki mesaj sayısı `messages` ile)
gönderildikten sonra şunlardan tam olarak biri gelir: `compaction_finished`
(`trigger`, `messages_before`, `messages_after` ve özet çağrısının `usage`
değeri), `compaction_failed` (`trigger`, `error`, `usage`; konuşma değişmez)
ya da `compaction_interrupted` (`trigger`). `trigger` değeri
`{"type":"manual"}`, `{"type":"automatic"}` ya da `{"type":"recovery"}`
olur. Kendiliğinden ya da kurtarma için yapılan sıkıştırma bir turun içinde,
turun `turn_started` olayı ile bitişi arasında olur; elle yapılan sıkıştırma
bir tur değildir. Konuşma sığmadığı için başarısız olan bir turun hata türü
`{"type":"context_overflow"}` olur. Protokolün `compact` komutu elle
sıkıştırmayı başlatır; satır kipi bu komutu hiç göndermez. Kurtarılan bir tur,
uçtan uca testlerden:

```
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":2,"event":{"type":"compaction_started","trigger":{"type":"recovery"},"messages":3}}
{"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","seq":3,"event":{"type":"compaction_finished","trigger":{"type":"recovery"},"messages_before":3,"messages_after":1,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}
```

Standart girdiden iki istem verilen bir çalıştırma, uçtan uca testlerden
(`cwd` kısaltıldı):

```
{"type":"session","protocol_version":3,"session_id":"01a26ac1-0f81-7153-8d5c-48f377c3e0e2","provider":"anthropic","model":"claude-opus-5-5","cwd":"/home/me/project","resumed":false,"message_count":0,"warnings":[]}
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
yanıtına göre değişir. Satır kipi çıktısı İngilizcedir.

## Güvenlik notları

- Araçlar sizin kullanıcı yetkilerinizle çalışır. Onay vermek, etkileri sınırlamaz.
- Yular'ın yapılandırma ve veri dosyalarına doğrudan okuma/yazma erişimi izin
  motoruyla korunur. İzin verilen bir kabuk komutu bu dosyalara, düz metin
  giriş token'larına ve kayıtlı konuşmalara yine erişebilir.
- `shell` alt sürecinin ortamından `ANTHROPIC_API_KEY` ve `OPENAI_API_KEY`
  çıkarılır; `env` gibi komutlar bu değişkenleri modele aktaramaz. Miras
  alınan diğer gizli bilgiler ve dosyalar yalıtılmaz.
- MCP sunucuları sizin yetkilerinizle çalışan programlardır ve yalnızca kendi
  `mcp.toml` dosyanızdan başlatılır; araç açıklamaları ve sonuçları model için
  güvenilmeyen içeriktir ([MCP sunucuları](#mcp-sunucuları)).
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
| `yular-mcp` | MCP istemcisi: MCP sunucularını stdio üzerinden çalıştırır ve araçlarını yular araçları olarak sunar |
| `yular-store` | SQLite ve bellek içi oturum deposu |
| `yular-core` | Ajan döngüsü, oturum durumu, bağlam yönetimi |
| `yular-tui` | Satır içi etkileşimli terminal arayüzü (girdi kutusu, slash komutları, onay diyalogları, oturum seçicisi, İngilizce ve Türkçe); CLI onu başlatır |
| `yular-cli` | `yular` komutu: terminalde arayüzü başlatır; istem, pipe ve betikler için satır kipini ve `--json`'u korur |

## Lisans

Tercihinize göre şu iki lisanstan biriyle lisanslanmıştır:

- Apache Lisansı, Sürüm 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT lisansı ([LICENSE-MIT](LICENSE-MIT))

Aksini açıkça belirtmediğiniz sürece, bu projeye dahil edilmek üzere bilerek
gönderdiğiniz her katkı, Apache-2.0 lisansında tanımlandığı şekilde, ek bir
koşul olmaksızın yukarıdaki gibi çift lisanslı sayılır.
