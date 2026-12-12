//! The interface's languages and every piece of text it shows.
//!
//! All text the interface itself words for the user comes from [`Text`], in
//! English or Turkish. Text that arrives already worded (error messages from
//! the core or the host, sign-in progress lines, tool output) is shown as it
//! came. Command names stay in English in both languages; their descriptions
//! are translated.
//!
//! The catalog is one table, written with the `catalog!` macro below. Every
//! entry must give both languages: an entry missing one does not match the
//! macro's pattern, so a missing translation is a compile error rather than
//! an empty string on screen.
//!
//! Text with values in it uses named placeholders, `{name}`, filled in by
//! [`Language::fill`]. A test checks that both languages of an entry use the
//! same placeholders.

/// A language the interface can be shown in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Language {
    /// English, the default.
    #[default]
    En,
    /// Turkish.
    Tr,
}

impl Language {
    /// Every language, in the order pickers list them.
    pub const ALL: [Language; 2] = [Language::En, Language::Tr];

    /// The language's code, as saved in the settings and typed after
    /// `/language`: `en` or `tr`.
    pub const fn code(self) -> &'static str {
        match self {
            Language::En => "en",
            Language::Tr => "tr",
        }
    }

    /// The language for a code, ignoring case and surrounding spaces.
    pub fn from_code(code: &str) -> Option<Language> {
        let code = code.trim();
        Language::ALL
            .into_iter()
            .find(|language| language.code().eq_ignore_ascii_case(code))
    }

    /// The language's own name for itself, which is how a person looking for
    /// their language recognises it whatever the current language is.
    pub const fn native_name(self) -> &'static str {
        match self {
            Language::En => "English",
            Language::Tr => "Türkçe",
        }
    }

    /// The text of `key` in this language, placeholders left as they are.
    pub fn text(self, key: Text) -> &'static str {
        key.get(self)
    }

    /// The text of `key` in this language with its placeholders filled in.
    ///
    /// `{name}` is replaced by the value paired with `name` in `args`. The
    /// template is read once from left to right, so a value that itself
    /// contains braces is never expanded again. A placeholder with no value
    /// is left as it is, which a test would notice.
    pub fn fill(self, key: Text, args: &[(&str, &str)]) -> String {
        fill(self.text(key), args)
    }
}

/// Fills the placeholders of `template`; see [`Language::fill`].
fn fill(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name_end = after.find('}');
        let value = name_end.and_then(|end| {
            let name = &after[..end];
            args.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (end, *value))
        });
        match value {
            Some((end, value)) => {
                out.push_str(value);
                rest = &after[end + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The placeholder names in a template, in order; for the catalog's tests.
#[cfg(test)]
fn placeholders(template: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(end) => {
                names.push(&after[..end]);
                rest = &after[end + 1..];
            }
            None => break,
        }
    }
    names.sort_unstable();
    names
}

/// Defines [`Text`], its list of every key, and the lookup, from one table of
/// `Key { en: "...", tr: "..." }` entries. Both languages are required by the
/// pattern.
macro_rules! catalog {
    ($( $key:ident { en: $en:literal, tr: $tr:literal } )*) => {
        /// A piece of text the interface shows. Each variant's documentation
        /// is its English text.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Text {
            $(
                #[doc = concat!("`", $en, "`")]
                $key,
            )*
        }

        impl Text {
            /// Every key, for tests that check the whole catalog.
            pub const ALL: &'static [Text] = &[$(Text::$key),*];

            /// The text in `language`, placeholders left as they are.
            pub const fn get(self, language: Language) -> &'static str {
                match self {
                    $(
                        Text::$key => match language {
                            Language::En => $en,
                            Language::Tr => $tr,
                        },
                    )*
                }
            }
        }
    };
}

catalog! {
    // --- Banner -----------------------------------------------------------
    BannerTitle { en: "yular v{version}", tr: "yular v{version}" }
    BannerHint {
        en: "/help for commands and keys",
        tr: "komutlar ve tuşlar için /help"
    }
    NotSignedIn { en: "no session — sign in with /login", tr: "oturum yok — /login ile giriş yapın" }
    NoSessionOpen {
        en: "no session — /resume, /new or /login",
        tr: "oturum yok — /resume, /new ya da /login"
    }

    // --- Status line and live area -----------------------------------------
    Thinking { en: "Thinking…", tr: "Düşünüyor…" }
    Working { en: "Working…", tr: "Çalışıyor…" }
    Interrupting { en: "Interrupting…", tr: "Kesiliyor…" }
    EscToInterrupt { en: "esc to interrupt", tr: "kesmek için esc" }
    EscToCancel { en: "esc to cancel", tr: "iptal için esc" }
    TurnTokens { en: "↓ {tokens} tokens", tr: "↓ {tokens} token" }
    Seconds { en: "{s}s", tr: "{s} sn" }
    MinutesSeconds { en: "{m}m {s}s", tr: "{m} dk {s} sn" }
    WaitingForBrowser { en: "Waiting for the browser…", tr: "Tarayıcı bekleniyor…" }
    SigningOut { en: "Signing out…", tr: "Çıkış yapılıyor…" }
    OpeningSession { en: "Opening the session…", tr: "Oturum açılıyor…" }
    LoadingSessions { en: "Loading sessions…", tr: "Oturumlar yükleniyor…" }
    Queued { en: "queued", tr: "sırada" }
    RetryingIn { en: "Retrying in {seconds}s…", tr: "{seconds} sn sonra yeniden denenecek…" }
    RetryAttempt { en: "attempt {attempt}/{max}", tr: "deneme {attempt}/{max}" }
    Compacting { en: "Compacting the conversation…", tr: "Konuşma sıkıştırılıyor…" }

    // --- Hint line -----------------------------------------------------------
    HintIdle {
        en: "/ for commands · shift+enter for a new line",
        tr: "komutlar için / · yeni satır için shift+enter"
    }
    HintBusy {
        en: "enter to queue a message · esc to interrupt",
        tr: "mesajı sıraya almak için enter · kesmek için esc"
    }
    HintExitAgain { en: "Press Ctrl+C again to exit", tr: "Çıkmak için Ctrl+C'ye tekrar basın" }
    MenuNoMatch { en: "No matching command", tr: "Eşleşen komut yok" }

    // --- Status bar ------------------------------------------------------------
    BarNoSession { en: "no session", tr: "oturum yok" }
    BarContext { en: "ctx {tokens}", tr: "bağlam {tokens}" }
    BarAutoApprove { en: "auto-approve", tr: "otomatik onay" }

    // --- Transcript --------------------------------------------------------------
    Interrupted { en: "Interrupted", tr: "Kesildi" }
    TurnMaxTokens {
        en: "The reply reached the output token limit and was cut short.",
        tr: "Yanıt çıktı token sınırına ulaştı ve yarıda kaldı."
    }
    TurnRefusal { en: "The model declined to answer.", tr: "Model yanıt vermeyi reddetti." }
    ErrorLine { en: "Error: {message}", tr: "Hata: {message}" }
    WarningLine { en: "Warning: {message}", tr: "Uyarı: {message}" }
    RejectedLine { en: "Not accepted: {reason}", tr: "Kabul edilmedi: {reason}" }
    RetryNote {
        en: "Temporary error: {message} — retrying (attempt {attempt} of {max})",
        tr: "Geçici hata: {message} — yeniden denenecek (deneme {attempt}/{max})"
    }
    HintAuth { en: "Sign in again with /login.", tr: "/login ile yeniden giriş yapın." }
    HintRateLimitedAfter {
        en: "The provider is limiting requests; try again in {seconds}s.",
        tr: "Sağlayıcı istekleri sınırlıyor; {seconds} sn sonra tekrar deneyin."
    }
    HintRateLimited {
        en: "The provider is limiting requests; try again shortly.",
        tr: "Sağlayıcı istekleri sınırlıyor; biraz sonra tekrar deneyin."
    }
    HintOverloaded {
        en: "The provider is busy; try again shortly.",
        tr: "Sağlayıcı şu an yoğun; biraz sonra tekrar deneyin."
    }
    HintNetwork {
        en: "Check your connection and try again.",
        tr: "Bağlantınızı kontrol edip tekrar deneyin."
    }
    HintStepLimit {
        en: "The turn reached its step limit; send a message to continue.",
        tr: "Tur adım sınırına ulaştı; devam etmek için bir mesaj gönderin."
    }
    HintContextOverflow {
        en: "The conversation is too long for the model. Summarize it with /compact, or start over with /new.",
        tr: "Konuşma model için fazla uzun. /compact ile özetleyin ya da /new ile baştan başlayın."
    }
    CompactingAutomatic {
        en: "The conversation is getting long; compacting it to make room.",
        tr: "Konuşma uzuyor; yer açmak için sıkıştırılıyor."
    }
    CompactingRecovery {
        en: "The conversation no longer fits in the model's context window; compacting it and trying again.",
        tr: "Konuşma artık modelin bağlam penceresine sığmıyor; sıkıştırılıp yeniden deneniyor."
    }
    Compacted {
        en: "Compacted: {before} → {after} messages",
        tr: "Sıkıştırıldı: {before} → {after} mesaj"
    }
    CompactionFailed {
        en: "Compacting failed, the conversation is unchanged: {message}",
        tr: "Sıkıştırma başarısız, konuşma değişmedi: {message}"
    }
    CompactionCancelled {
        en: "Compacting cancelled; the conversation is unchanged.",
        tr: "Sıkıştırma iptal edildi; konuşma değişmedi."
    }
    ToolDenied { en: "Denied", tr: "Reddedildi" }
    ToolNotRun { en: "Not run", tr: "Çalıştırılmadı" }
    ToolCancelled { en: "Cancelled", tr: "İptal edildi" }
    ToolNoOutput { en: "(no output)", tr: "(çıktı yok)" }
    ToolUnknownCall { en: "unknown tool call {id}", tr: "bilinmeyen araç çağrısı {id}" }
    MoreLines { en: "… +{count} lines", tr: "… +{count} satır" }
    DiffSummary {
        en: "{path}: +{added} −{removed}",
        tr: "{path}: +{added} −{removed}"
    }
    EarlierMessages { en: "… {count} earlier messages", tr: "… {count} önceki mesaj" }

    // --- Approval dialog -------------------------------------------------------
    ApproveRead { en: "Read a file", tr: "Dosya okuma" }
    ApproveWrite { en: "Change a file", tr: "Dosya değiştirme" }
    ApproveExecute { en: "Run a command", tr: "Komut çalıştırma" }
    ApproveUnknown { en: "Use the {tool} tool", tr: "{tool} aracını kullanma" }
    ApproveQuestion { en: "Do you want to allow this?", tr: "Buna izin verilsin mi?" }
    ApproveYes { en: "Yes", tr: "Evet" }
    ApproveRemember { en: "Yes, and remember: {label} ({scope})", tr: "Evet, ve hatırla: {label} ({scope})" }
    ScopeSession { en: "this session", tr: "bu oturum" }
    ScopeProject { en: "this project", tr: "bu proje" }
    ApproveNo { en: "No", tr: "Hayır" }
    ApproveNoTell {
        en: "No, and tell yular what to do instead",
        tr: "Hayır, ve yular'a ne yapacağını söyle"
    }
    ApproveReasonPrompt {
        en: "What should yular do instead? (enter to send, esc to go back)",
        tr: "yular bunun yerine ne yapsın? (göndermek için enter, geri dönmek için esc)"
    }
    ApproveHint {
        en: "↑↓ to choose · enter to confirm · y yes · n no · esc to deny",
        tr: "↑↓ seç · enter onayla · y evet · n hayır · esc reddet"
    }
    TraceAllowed { en: "Allowed", tr: "İzin verildi" }
    TraceRemembered { en: "Allowed and remembered: {label}", tr: "İzin verildi ve hatırlandı: {label}" }
    TraceDenied { en: "Denied", tr: "Reddedildi" }
    TraceDeniedReason { en: "Denied: {reason}", tr: "Reddedildi: {reason}" }

    // --- Pickers ---------------------------------------------------------------
    PickLoginProvider { en: "Sign in to which provider?", tr: "Hangi sağlayıcıya giriş yapılsın?" }
    PickLogoutProvider { en: "Sign out of which provider?", tr: "Hangi sağlayıcıdan çıkış yapılsın?" }
    PickLanguage { en: "Interface language", tr: "Arayüz dili" }
    PickSession { en: "Resume a session", tr: "Bir oturuma devam et" }
    PickSessionAll { en: "Resume a session (all directories)", tr: "Bir oturuma devam et (tüm dizinler)" }
    PickerHint {
        en: "↑↓ to choose · enter to select · esc to cancel",
        tr: "↑↓ seç · enter onayla · esc iptal"
    }
    PickerSessionHint {
        en: "↑↓ to choose · enter to resume · a for all directories · esc to cancel",
        tr: "↑↓ seç · enter devam et · a tüm dizinler · esc iptal"
    }
    PickerSessionHintAll {
        en: "↑↓ to choose · enter to resume · a for this directory · esc to cancel",
        tr: "↑↓ seç · enter devam et · a yalnız bu dizin · esc iptal"
    }
    NoSessionsHere { en: "No saved sessions in this directory.", tr: "Bu dizinde kayıtlı oturum yok." }
    NoSessionsAll { en: "No saved sessions.", tr: "Kayıtlı oturum yok." }
    SessionRow { en: "{age} · {count} messages", tr: "{age} · {count} mesaj" }
    Untitled { en: "(untitled)", tr: "(başlıksız)" }
    AgoJustNow { en: "just now", tr: "az önce" }
    AgoMinutes { en: "{n}m ago", tr: "{n} dk önce" }
    AgoHours { en: "{n}h ago", tr: "{n} sa önce" }
    AgoDays { en: "{n}d ago", tr: "{n} gün önce" }
    ProviderAnthropic { en: "Anthropic (Claude)", tr: "Anthropic (Claude)" }
    ProviderOpenAi { en: "OpenAI (ChatGPT)", tr: "OpenAI (ChatGPT)" }

    // --- Slash commands ----------------------------------------------------------
    AboutHelp { en: "Show the commands and keys", tr: "Komutları ve tuşları göster" }
    AboutLogin { en: "Sign in to a provider", tr: "Bir sağlayıcıya giriş yap" }
    AboutLogout { en: "Sign out of a provider", tr: "Bir sağlayıcıdan çıkış yap" }
    AboutStatus { en: "Show the session and sign-in status", tr: "Oturum ve giriş durumunu göster" }
    AboutMcp { en: "Show the MCP servers and their tools", tr: "MCP sunucularını ve araçlarını göster" }
    AboutModel { en: "Show or change the model", tr: "Modeli göster ya da değiştir" }
    AboutProvider { en: "Switch the session to another provider", tr: "Oturumu başka bir sağlayıcıya geçir" }
    AboutResume { en: "Resume a saved session", tr: "Kayıtlı bir oturuma devam et" }
    AboutCompact {
        en: "Summarize the older part of the conversation to free up context",
        tr: "Bağlamda yer açmak için konuşmanın eski kısmını özetle"
    }
    AboutNew { en: "Start a new session", tr: "Yeni bir oturum başlat" }
    AboutLanguage { en: "Change the interface language", tr: "Arayüz dilini değiştir" }
    AboutExit { en: "Exit yular", tr: "yular'dan çık" }
    UnknownCommand {
        en: "Unknown command /{name}. Type /help for the list.",
        tr: "Bilinmeyen komut: /{name}. Liste için /help yazın."
    }
    BadArgument { en: "/{name} does not take {argument}.", tr: "/{name} komutu {argument} almaz." }
    MissingArgument { en: "/{name} needs an argument.", tr: "/{name} komutu bir argüman ister." }
    Usage { en: "Usage: {usage}", tr: "Kullanım: {usage}" }
    BusyTurn {
        en: "A turn is running; press esc to interrupt it first.",
        tr: "Bir tur çalışıyor; önce esc ile kesin."
    }
    BusyHost {
        en: "Wait for the current operation to finish.",
        tr: "Süren işlemin bitmesini bekleyin."
    }
    BusyCompacting {
        en: "The conversation is being compacted; press esc to cancel it first.",
        tr: "Konuşma sıkıştırılıyor; önce esc ile iptal edin."
    }
    NoSessionPrompt {
        en: "No session is open. Sign in with /login first; your message is kept.",
        tr: "Açık oturum yok. Önce /login ile giriş yapın; mesajınız korunuyor."
    }
    NoSessionPromptOther {
        en: "No session is open. Open one with /resume or /new, or sign in with /login; your message is kept.",
        tr: "Açık oturum yok. /resume ya da /new ile bir oturum açın veya /login ile giriş yapın; mesajınız korunuyor."
    }
    StartHint { en: "Sign in with /login to start.", tr: "Başlamak için /login ile giriş yapın." }

    // --- /help -------------------------------------------------------------------
    HelpCommands { en: "Commands", tr: "Komutlar" }
    HelpKeys { en: "Keys", tr: "Tuşlar" }
    KeyEnter { en: "enter  send the message", tr: "enter  mesajı gönder" }
    KeyNewline {
        en: "shift+enter, alt+enter, ctrl+j or \\ then enter  new line",
        tr: "shift+enter, alt+enter, ctrl+j ya da \\ ve enter  yeni satır"
    }
    KeyHistory { en: "↑ ↓  earlier messages", tr: "↑ ↓  önceki mesajlar" }
    KeyEditing {
        en: "ctrl+a/e start/end · ctrl+u/k delete to start/end · ctrl+w delete word",
        tr: "ctrl+a/e başa/sona · ctrl+u/k başa/sona kadar sil · ctrl+w kelime sil"
    }
    KeyTab { en: "tab  complete a command", tr: "tab  komutu tamamla" }
    KeyEsc {
        en: "esc  interrupt the turn, close a menu or cancel a sign-in",
        tr: "esc  turu kes, menüyü kapat ya da girişi iptal et"
    }
    KeyCtrlC {
        en: "ctrl+c  clear the input or interrupt; twice to exit",
        tr: "ctrl+c  girdiyi temizle ya da kes; çıkmak için iki kez"
    }
    KeyCtrlD { en: "ctrl+d  exit when the input is empty", tr: "ctrl+d  girdi boşken çık" }
    KeyCtrlL { en: "ctrl+l  redraw the screen", tr: "ctrl+l  ekranı yeniden çiz" }

    // --- /status -----------------------------------------------------------------
    StatusVersion { en: "Version: {version}", tr: "Sürüm: {version}" }
    StatusSession { en: "Session: {id}", tr: "Oturum: {id}" }
    StatusSessionUnsaved {
        en: "Session: {id} (not saved; it ends when yular exits)",
        tr: "Oturum: {id} (kaydedilmiyor; yular kapanınca sona erer)"
    }
    StatusNoSession { en: "Session: none", tr: "Oturum: yok" }
    StatusModel { en: "Model: {model}", tr: "Model: {model}" }
    StatusProvider { en: "Provider: {provider}", tr: "Sağlayıcı: {provider}" }
    StatusCredential { en: "Credential: {credential}", tr: "Kimlik: {credential}" }
    StatusDirectory { en: "Directory: {cwd}", tr: "Dizin: {cwd}" }
    StatusMessages {
        en: "Messages: {count} at opening · {turns} turns since",
        tr: "Mesajlar: açılışta {count} · sonrasında {turns} tur"
    }
    StatusTokens {
        en: "Tokens: {input} in · {output} out · last context {context}",
        tr: "Token: {input} girdi · {output} çıktı · son bağlam {context}"
    }
    StatusAutoApproveOn { en: "Auto-approve: on", tr: "Otomatik onay: açık" }
    StatusAutoApproveOff { en: "Auto-approve: off", tr: "Otomatik onay: kapalı" }
    StatusLanguage { en: "Language: {language}", tr: "Dil: {language}" }
    StatusSignIn { en: "Sign-in:", tr: "Giriş durumu:" }

    // --- /mcp --------------------------------------------------------------------
    McpHeading { en: "MCP servers (from {path}):", tr: "MCP sunucuları ({path} dosyasından):" }
    McpConnected { en: "{name}: connected · {server} {version}", tr: "{name}: bağlı · {server} {version}" }
    McpTools { en: "tools ({count}): {tools}", tr: "araçlar ({count}): {tools}" }
    McpNoTools { en: "it offers no tools", tr: "hiç araç sunmuyor" }
    McpFailed { en: "{name}: did not start: {reason}", tr: "{name}: başlatılamadı: {reason}" }
    McpDisabled { en: "{name}: disabled (enabled = false)", tr: "{name}: devre dışı (enabled = false)" }
    McpNotConfigured {
        en: "No MCP servers are configured. yular reads them from {path}.",
        tr: "Yapılandırılmış MCP sunucusu yok. yular onları {path} dosyasından okur."
    }
    McpNoServers {
        en: "{path} configures no MCP servers.",
        tr: "{path} hiçbir MCP sunucusu tanımlamıyor."
    }
    McpAddHint {
        en: "To add one, write a [servers.<name>] table with command = \"…\" (and args = […]) there, then restart yular.",
        tr: "Eklemek için oraya command = \"…\" (ve args = […]) içeren bir [servers.<name>] tablosu yazın, sonra yular'ı yeniden başlatın."
    }
    McpApproval {
        en: "MCP tools ask before every call; allow one for good with a rule in permissions.toml: tool = \"<server>__<tool>\".",
        tr: "MCP araçları her çağrıdan önce sorar; birine kalıcı izin için permissions.toml'a tool = \"<sunucu>__<araç>\" içeren bir kural yazın."
    }

    // --- Sessions, sign-in, settings ----------------------------------------------
    ModelCurrent {
        en: "Model: {model}. Change it with /model <id>.",
        tr: "Model: {model}. Değiştirmek için /model <id>."
    }
    SessionNew { en: "New session {id} · {model} · {credential}", tr: "Yeni oturum {id} · {model} · {credential}" }
    SessionResumed {
        en: "Resumed session {id} ({count} messages) · {model} · {credential}",
        tr: "Oturum {id} sürdürülüyor ({count} mesaj) · {model} · {credential}"
    }
    SessionReopened {
        en: "Session {id} reopened · {model} · {credential}",
        tr: "Oturum {id} yeniden açıldı · {model} · {credential}"
    }
    SessionAlreadyOpen { en: "That session is already open.", tr: "Bu oturum zaten açık." }
    SessionStillClosing {
        en: "it has not finished closing (a tool call may still be running). Try again in a moment.",
        tr: "henüz kapanmadı (bir araç çağrısı hâlâ çalışıyor olabilir). Biraz sonra tekrar deneyin."
    }
    OpenFailed { en: "Could not open the session: {message}", tr: "Oturum açılamadı: {message}" }
    PreviousSession {
        en: "The previous session is saved; return to it with /resume {id}.",
        tr: "Önceki oturum kaydedildi; /resume {id} ile ona dönebilirsiniz."
    }
    SessionLost {
        en: "The session closed unexpectedly. Start a new one with /new.",
        tr: "Oturum beklenmedik şekilde kapandı. /new ile yenisini başlatın."
    }
    SessionsFailed { en: "Could not list the sessions: {message}", tr: "Oturumlar listelenemedi: {message}" }
    SignedIn { en: "Signed in to {provider}.", tr: "{provider} hesabına giriş yapıldı." }
    SignInFailed { en: "Sign-in failed: {message}", tr: "Giriş başarısız: {message}" }
    SignInCancelled { en: "Sign-in cancelled.", tr: "Giriş iptal edildi." }
    SignedOut { en: "Signed out of {provider}.", tr: "{provider} hesabından çıkış yapıldı." }
    SignOutFailed { en: "Sign-out failed: {message}", tr: "Çıkış başarısız: {message}" }
    SignOutCancelled { en: "Sign-out cancelled.", tr: "Çıkış iptal edildi." }
    OtherProvider {
        en: "This session uses {current}; switch with /provider {provider}.",
        tr: "Bu oturum {current} kullanıyor; /provider {provider} ile geçebilirsiniz."
    }
    LanguageChanged { en: "Language: {language}", tr: "Dil: {language}" }
    LanguageSaveFailed {
        en: "Could not save the language: {message}",
        tr: "Dil kaydedilemedi: {message}"
    }
    ResumeHint { en: "Resume with: yular --resume {id}", tr: "Devam etmek için: yular --resume {id}" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_is_the_default_language() {
        assert_eq!(Language::default(), Language::En);
    }

    #[test]
    fn codes_round_trip_and_ignore_case() {
        for language in Language::ALL {
            assert_eq!(Language::from_code(language.code()), Some(language));
        }
        assert_eq!(Language::from_code(" TR "), Some(Language::Tr));
        assert_eq!(Language::from_code("de"), None);
    }

    #[test]
    fn every_entry_is_filled_in_both_languages() {
        for key in Text::ALL {
            for language in Language::ALL {
                assert!(
                    !key.get(language).trim().is_empty(),
                    "{key:?} is empty in {language:?}"
                );
            }
        }
    }

    #[test]
    fn both_languages_of_an_entry_use_the_same_placeholders() {
        for key in Text::ALL {
            assert_eq!(
                placeholders(key.get(Language::En)),
                placeholders(key.get(Language::Tr)),
                "{key:?}"
            );
        }
    }

    #[test]
    fn turkish_text_is_actually_translated() {
        let translated = Text::ALL
            .iter()
            .filter(|key| key.get(Language::En) != key.get(Language::Tr))
            .count();
        // A few entries are the same in both (names, numbers); most are not.
        assert!(translated * 10 >= Text::ALL.len() * 8);
        assert_eq!(Language::Tr.text(Text::ApproveYes), "Evet");
    }

    #[test]
    fn placeholders_are_filled_once_from_left_to_right() {
        assert_eq!(
            fill("a {x} b {y} {x}", &[("x", "1"), ("y", "{x}")]),
            "a 1 b {x} 1"
        );
        assert_eq!(fill("{missing} {", &[]), "{missing} {");
        assert_eq!(
            Language::Tr.fill(Text::MoreLines, &[("count", "3")]),
            "… +3 satır"
        );
    }
}
