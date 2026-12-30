//! What a client shows of Nunc by itself, in the language of Windows: settings, modes, commands and
//! what is asked. The identifiers and the values are the same in every language. What is said in the
//! conversation is in English: the journal keeps it, and the model reads it.

use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

macro_rules! words {
    ($($name:ident)*) => {
        /// Each language of SEMPER has all of them.
        pub struct Words {
            $(pub $name: &'static str,)*
        }

        #[cfg(test)]
        impl Words {
            fn all(&self) -> Vec<(&'static str, &'static str)> {
                vec![$((stringify!($name), self.$name)),*]
            }
        }
    };
}

words! {
    language
    same_as_messages
    compact_at
    about_compact_at
    delegate
    about_delegate
    suggestions
    about_suggestions
    delegate_model
    same_model
    model
    effort
    usual_effort
    no_key
    choose_model
    price
    local_price
    unknown_price
    auto
    about_auto
    ask
    about_ask
    edits
    about_edits
    compact
    what_to_keep
    init
    review
    what_to_review
    status
    mcp
    allow
    reject
    allow_edits
    allow_tool
    allow_command
    allow_address
    send_key
    address_changed
    address_is_new
    other
    about_other
    several_questions
    sign_in
}

/// For who did not say: the terminal, and `nunc run`.
impl Default for &'static Words {
    fn default() -> Self {
        &ENGLISH
    }
}

/// Puts a value in the place of `{name}`.
pub fn fill(text: &str, name: &str, value: &str) -> String {
    text.replace(&format!("{{{name}}}"), value)
}

/// Those of a language, as "fr" or "fr-CA". English if it is not one of them.
pub fn of(language: &str) -> &'static Words {
    let main = language.split(['-', '_']).next().unwrap_or_default().to_lowercase();
    ALL.iter().find(|(code, _)| *code == main).map_or(&ENGLISH, |(_, words)| words)
}

/// Those of the language in which Windows shows itself.
pub fn of_windows() -> &'static Words {
    // SAFETY: it takes nothing, and gives a number.
    of(code(unsafe { GetUserDefaultUILanguage() }))
}

/// The ten low bits are the language, the others the country.
fn code(windows: u16) -> &'static str {
    match windows & 0x3ff {
        0x04 => "zh",
        0x07 => "de",
        0x0a => "es",
        0x0c => "fr",
        0x10 => "it",
        0x11 => "ja",
        0x12 => "ko",
        0x13 => "nl",
        0x15 => "pl",
        0x16 => "pt",
        _ => "en",
    }
}

const ENGLISH: Words = Words {
    language: "Language of the answers",
    same_as_messages: "Same as your messages",
    compact_at: "Summary at",
    about_compact_at: "Of the context of the model, or at {limit} tokens",
    delegate: "Helpers",
    about_delegate: "They read and search at the same time",
    suggestions: "Suggestions",
    about_suggestions: "Guesses your next message: one more small request",
    delegate_model: "Model of helpers",
    same_model: "Same model",
    model: "Model",
    effort: "Effort",
    usual_effort: "default",
    no_key: "No key or no model found",
    choose_model: "Choose a model",
    price: "{price} for 1M tokens",
    local_price: "on this computer",
    unknown_price: "price unknown",
    auto: "Auto",
    about_auto: "Works alone in the project, asks for what matters",
    ask: "Ask",
    about_ask: "Asks before each command and each change",
    edits: "Accept edits",
    about_edits: "Changes files of the project alone, asks before each command",
    compact: "Summarize the conversation now, to make room",
    what_to_keep: "what the summary must keep",
    init: "Write AGENTS.md: what an agent must know of this project",
    review: "Have the changes looked at with fresh eyes",
    what_to_review: "a branch or a commit to compare with, or what to look at",
    status: "Model, size, cost and settings of this session",
    mcp: "The servers of tools, and what each one offers",
    allow: "Allow",
    reject: "Reject",
    allow_edits: "Allow all edits in this session",
    allow_tool: "Allow this tool in this session",
    allow_command: "Allow this exact command in this session",
    allow_address: "Allow this address",
    send_key: "Send the key {key} and the conversation to {address}",
    address_changed: "The list of models changed it. It was {before}",
    address_is_new: "This provider is new in the list of models.",
    other: "Other",
    about_other: "Another answer, or a word on your choice",
    several_questions: "Some choices are yours.",
    sign_in: "Providers and keys",
};

const ALL: [(&str, Words); 11] = [
    ("en", ENGLISH),
    (
        "fr",
        Words {
            language: "Langue des réponses",
            same_as_messages: "Celle de tes messages",
            compact_at: "Résumé à",
            about_compact_at: "Du contexte du modèle, ou à {limit} tokens",
            delegate: "Sous-agents",
            about_delegate: "Ils lisent et cherchent en même temps",
            suggestions: "Suggestions",
            about_suggestions: "Devine ton prochain message : une petite requête de plus",
            delegate_model: "Modèle des sous-agents",
            same_model: "Même modèle",
            model: "Modèle",
            effort: "Effort",
            usual_effort: "par défaut",
            no_key: "Aucune clé ou aucun modèle trouvé",
            choose_model: "Choisis un modèle",
            price: "{price} pour 1 M de tokens",
            local_price: "sur cet ordinateur",
            unknown_price: "prix inconnu",
            auto: "Auto",
            about_auto: "Travaille seul dans le projet, demande pour ce qui compte",
            ask: "Demander",
            about_ask: "Demande avant chaque commande et chaque modification",
            edits: "Accepter les modifications",
            about_edits: "Modifie seul les fichiers du projet, demande avant chaque commande",
            compact: "Résumer la conversation maintenant, pour faire de la place",
            what_to_keep: "ce que le résumé doit garder",
            init: "Écrire AGENTS.md : ce qu’un agent doit savoir de ce projet",
            review: "Faire relire les modifications d’un œil neuf",
            what_to_review: "une branche ou un commit à comparer, ou ce qu’il faut regarder",
            status: "Modèle, taille, coût et réglages de cette session",
            mcp: "Les serveurs d’outils, et ce que chacun offre",
            allow: "Autoriser",
            reject: "Refuser",
            allow_edits: "Autoriser toutes les modifications dans cette session",
            allow_tool: "Autoriser cet outil dans cette session",
            allow_command: "Autoriser cette commande exacte dans cette session",
            allow_address: "Autoriser cette adresse",
            send_key: "Envoyer la clé {key} et la conversation à {address}",
            address_changed: "La liste des modèles l’a changée. C’était {before}",
            address_is_new: "Ce fournisseur est nouveau dans la liste des modèles.",
            other: "Autre",
            about_other: "Une autre réponse, ou un mot sur ton choix",
            several_questions: "Quelques choix te reviennent.",
            sign_in: "Fournisseurs et clés",
        },
    ),
    (
        "de",
        Words {
            language: "Sprache der Antworten",
            same_as_messages: "Wie in deinen Nachrichten",
            compact_at: "Zusammenfassen bei",
            about_compact_at: "Des Modellkontexts, oder bei {limit} Tokens",
            delegate: "Subagenten",
            about_delegate: "Sie lesen und suchen gleichzeitig",
            suggestions: "Vorschläge",
            about_suggestions: "Errät deine nächste Nachricht: eine kleine Anfrage mehr",
            delegate_model: "Modell der Subagenten",
            same_model: "Gleiches Modell",
            model: "Modell",
            effort: "Aufwand",
            usual_effort: "Standard",
            no_key: "Kein Schlüssel oder kein Modell gefunden",
            choose_model: "Modell wählen",
            price: "{price} für 1 Mio. Tokens",
            local_price: "auf diesem Computer",
            unknown_price: "Preis unbekannt",
            auto: "Auto",
            about_auto: "Arbeitet im Projekt selbstständig, fragt bei Wichtigem",
            ask: "Fragen",
            about_ask: "Fragt vor jedem Befehl und jeder Änderung",
            edits: "Änderungen annehmen",
            about_edits: "Ändert Projektdateien selbstständig, fragt vor jedem Befehl",
            compact: "Die Unterhaltung jetzt zusammenfassen, um Platz zu schaffen",
            what_to_keep: "was die Zusammenfassung behalten soll",
            init: "AGENTS.md schreiben: was ein Agent über dieses Projekt wissen muss",
            review: "Die Änderungen mit frischem Blick prüfen lassen",
            what_to_review: "ein Branch oder Commit zum Vergleich, oder was geprüft werden soll",
            status: "Modell, Größe, Kosten und Einstellungen dieser Sitzung",
            mcp: "Die Tool-Server und was jeder anbietet",
            allow: "Erlauben",
            reject: "Ablehnen",
            allow_edits: "Alle Änderungen in dieser Sitzung erlauben",
            allow_tool: "Dieses Tool in dieser Sitzung erlauben",
            allow_command: "Genau diesen Befehl in dieser Sitzung erlauben",
            allow_address: "Diese Adresse erlauben",
            send_key: "Den Schlüssel {key} und die Unterhaltung an {address} senden",
            address_changed: "Die Modellliste hat sie geändert. Vorher: {before}",
            address_is_new: "Dieser Anbieter ist neu in der Modellliste.",
            other: "Andere",
            about_other: "Eine andere Antwort oder eine Anmerkung zu deiner Wahl",
            several_questions: "Einige Entscheidungen liegen bei dir.",
            sign_in: "Anbieter und Schlüssel",
        },
    ),
    (
        "es",
        Words {
            language: "Idioma de las respuestas",
            same_as_messages: "El de tus mensajes",
            compact_at: "Resumir al",
            about_compact_at: "Del contexto del modelo, o al llegar a {limit} tokens",
            delegate: "Subagentes",
            about_delegate: "Leen y buscan al mismo tiempo",
            suggestions: "Sugerencias",
            about_suggestions: "Adivina tu próximo mensaje: una pequeña petición más",
            delegate_model: "Modelo de los subagentes",
            same_model: "El mismo modelo",
            model: "Modelo",
            effort: "Esfuerzo",
            usual_effort: "predeterminado",
            no_key: "No se encontró ninguna clave o ningún modelo",
            choose_model: "Elige un modelo",
            price: "{price} por 1 M de tokens",
            local_price: "en este ordenador",
            unknown_price: "precio desconocido",
            auto: "Auto",
            about_auto: "Trabaja solo en el proyecto, pregunta lo importante",
            ask: "Preguntar",
            about_ask: "Pregunta antes de cada comando y cada cambio",
            edits: "Aceptar cambios",
            about_edits: "Cambia solo los archivos del proyecto, pregunta antes de cada comando",
            compact: "Resumir la conversación ahora, para hacer sitio",
            what_to_keep: "lo que el resumen debe conservar",
            init: "Escribir AGENTS.md: lo que un agente debe saber de este proyecto",
            review: "Hacer revisar los cambios con otros ojos",
            what_to_review: "una rama o un commit con que comparar, o qué revisar",
            status: "Modelo, tamaño, coste y ajustes de esta sesión",
            mcp: "Los servidores de herramientas y lo que ofrece cada uno",
            allow: "Permitir",
            reject: "Rechazar",
            allow_edits: "Permitir todos los cambios en esta sesión",
            allow_tool: "Permitir esta herramienta en esta sesión",
            allow_command: "Permitir este comando exacto en esta sesión",
            allow_address: "Permitir esta dirección",
            send_key: "Enviar la clave {key} y la conversación a {address}",
            address_changed: "La lista de modelos la cambió. Era {before}",
            address_is_new: "Este proveedor es nuevo en la lista de modelos.",
            other: "Otra",
            about_other: "Otra respuesta, o un comentario sobre tu elección",
            several_questions: "Algunas decisiones son tuyas.",
            sign_in: "Proveedores y claves",
        },
    ),
    (
        "it",
        Words {
            language: "Lingua delle risposte",
            same_as_messages: "Quella dei tuoi messaggi",
            compact_at: "Riassunto al",
            about_compact_at: "Del contesto del modello, oppure a {limit} token",
            delegate: "Sottoagenti",
            about_delegate: "Leggono e cercano contemporaneamente",
            suggestions: "Suggerimenti",
            about_suggestions: "Indovina il tuo prossimo messaggio: una piccola richiesta in più",
            delegate_model: "Modello dei sottoagenti",
            same_model: "Stesso modello",
            model: "Modello",
            effort: "Impegno",
            usual_effort: "predefinito",
            no_key: "Nessuna chiave o nessun modello trovato",
            choose_model: "Scegli un modello",
            price: "{price} per 1 M di token",
            local_price: "su questo computer",
            unknown_price: "prezzo sconosciuto",
            auto: "Auto",
            about_auto: "Lavora da solo nel progetto, chiede per ciò che conta",
            ask: "Chiedi",
            about_ask: "Chiede prima di ogni comando e di ogni modifica",
            edits: "Accetta modifiche",
            about_edits: "Modifica da solo i file del progetto, chiede prima di ogni comando",
            compact: "Riassumere ora la conversazione, per fare spazio",
            what_to_keep: "ciò che il riassunto deve conservare",
            init: "Scrivere AGENTS.md: ciò che un agente deve sapere di questo progetto",
            review: "Far rivedere le modifiche con occhi nuovi",
            what_to_review: "un branch o un commit con cui confrontare, o che cosa guardare",
            status: "Modello, dimensione, costo e impostazioni di questa sessione",
            mcp: "I server di strumenti e ciò che offre ciascuno",
            allow: "Consenti",
            reject: "Rifiuta",
            allow_edits: "Consenti tutte le modifiche in questa sessione",
            allow_tool: "Consenti questo strumento in questa sessione",
            allow_command: "Consenti questo comando esatto in questa sessione",
            allow_address: "Consenti questo indirizzo",
            send_key: "Inviare la chiave {key} e la conversazione a {address}",
            address_changed: "L’elenco dei modelli lo ha cambiato. Era {before}",
            address_is_new: "Questo fornitore è nuovo nell’elenco dei modelli.",
            other: "Altro",
            about_other: "Un’altra risposta, o un commento sulla tua scelta",
            several_questions: "Alcune scelte spettano a te.",
            sign_in: "Fornitori e chiavi",
        },
    ),
    (
        "ja",
        Words {
            language: "回答の言語",
            same_as_messages: "メッセージと同じ言語",
            compact_at: "要約のタイミング",
            about_compact_at: "モデルのコンテキストに対する割合。または {limit} トークンに達したとき",
            delegate: "サブエージェント",
            about_delegate: "同時に読み取りと検索を行います",
            suggestions: "提案",
            about_suggestions: "次のメッセージを予測します。小さなリクエストが 1 回増えます",
            delegate_model: "サブエージェントのモデル",
            same_model: "同じモデル",
            model: "モデル",
            effort: "推論レベル",
            usual_effort: "既定",
            no_key: "キーまたはモデルが見つかりません",
            choose_model: "モデルを選択",
            price: "100 万トークンあたり {price}",
            local_price: "このコンピューター上",
            unknown_price: "料金不明",
            auto: "自動",
            about_auto: "プロジェクト内では自動で作業し、重要なことは確認します",
            ask: "確認",
            about_ask: "コマンドと変更のたびに確認します",
            edits: "変更を許可",
            about_edits: "プロジェクトのファイルは自動で変更し、コマンドのたびに確認します",
            compact: "会話を今すぐ要約して、空きを作る",
            what_to_keep: "要約に残す内容",
            init: "AGENTS.md を作成：エージェントがこのプロジェクトについて知るべきこと",
            review: "変更を新しい視点でレビューしてもらう",
            what_to_review: "比較するブランチやコミット、または確認する内容",
            status: "このセッションのモデル、サイズ、費用、設定",
            mcp: "ツールのサーバーと、それぞれが提供するもの",
            allow: "許可",
            reject: "拒否",
            allow_edits: "このセッションではすべての変更を許可",
            allow_tool: "このセッションではこのツールを許可",
            allow_command: "このセッションではこのコマンドのみを許可",
            allow_address: "このアドレスを許可",
            send_key: "キー {key} と会話を {address} に送信",
            address_changed: "モデルの一覧で変更されました。以前のアドレス：{before}",
            address_is_new: "このプロバイダーはモデルの一覧に新しく追加されました。",
            other: "その他",
            about_other: "別の回答、または選択についてのひと言",
            several_questions: "いくつか選んでください。",
            sign_in: "プロバイダーとキー",
        },
    ),
    (
        "ko",
        Words {
            language: "답변 언어",
            same_as_messages: "내 메시지와 같은 언어",
            compact_at: "요약 시점",
            about_compact_at: "모델 컨텍스트 대비 비율, 또는 {limit} 토큰에 도달했을 때",
            delegate: "하위 에이전트",
            about_delegate: "동시에 읽고 검색해요",
            suggestions: "제안",
            about_suggestions: "다음 메시지를 예측해요. 작은 요청이 한 번 더 들어요",
            delegate_model: "하위 에이전트 모델",
            same_model: "같은 모델",
            model: "모델",
            effort: "추론 강도",
            usual_effort: "기본값",
            no_key: "키 또는 모델을 찾을 수 없음",
            choose_model: "모델 선택",
            price: "100만 토큰당 {price}",
            local_price: "이 컴퓨터에서 실행",
            unknown_price: "가격 알 수 없음",
            auto: "자동",
            about_auto: "프로젝트 안에서는 스스로 작업하고, 중요한 일은 물어봐요",
            ask: "묻기",
            about_ask: "명령과 변경마다 먼저 물어봐요",
            edits: "변경 허용",
            about_edits: "프로젝트 파일은 스스로 변경하고, 명령마다 먼저 물어봐요",
            compact: "지금 대화를 요약해 공간 확보",
            what_to_keep: "요약에 남길 내용",
            init: "AGENTS.md 작성: 에이전트가 이 프로젝트에 대해 알아야 할 것",
            review: "변경 사항을 새로운 시각으로 검토",
            what_to_review: "비교할 브랜치나 커밋, 또는 살펴볼 내용",
            status: "이 세션의 모델, 크기, 비용, 설정",
            mcp: "도구 서버와 각 서버가 제공하는 것",
            allow: "허용",
            reject: "거부",
            allow_edits: "이 세션에서 모든 변경 허용",
            allow_tool: "이 세션에서 이 도구 허용",
            allow_command: "이 세션에서 이 명령만 허용",
            allow_address: "이 주소 허용",
            send_key: "키 {key} 및 대화를 다음 주소로 보내기: {address}",
            address_changed: "모델 목록에서 변경되었어요. 이전 주소: {before}",
            address_is_new: "모델 목록에 새로 추가된 제공업체예요.",
            other: "기타",
            about_other: "다른 답변 또는 선택에 대한 한마디",
            several_questions: "몇 가지를 선택해 주세요.",
            sign_in: "제공업체와 키",
        },
    ),
    (
        "nl",
        Words {
            language: "Taal van de antwoorden",
            same_as_messages: "Die van je berichten",
            compact_at: "Samenvatten bij",
            about_compact_at: "Van de context van het model, of bij {limit} tokens",
            delegate: "Subagents",
            about_delegate: "Ze lezen en zoeken tegelijkertijd",
            suggestions: "Suggesties",
            about_suggestions: "Raadt je volgende bericht: één klein verzoek extra",
            delegate_model: "Model van de subagents",
            same_model: "Hetzelfde model",
            model: "Model",
            effort: "Inspanning",
            usual_effort: "standaard",
            no_key: "Geen sleutel of geen model gevonden",
            choose_model: "Kies een model",
            price: "{price} per 1 mln. tokens",
            local_price: "op deze computer",
            unknown_price: "prijs onbekend",
            auto: "Auto",
            about_auto: "Werkt zelfstandig in het project, vraagt bij wat belangrijk is",
            ask: "Vragen",
            about_ask: "Vraagt vóór elk commando en elke wijziging",
            edits: "Wijzigingen accepteren",
            about_edits: "Wijzigt projectbestanden zelfstandig, vraagt vóór elk commando",
            compact: "Het gesprek nu samenvatten, om ruimte te maken",
            what_to_keep: "wat de samenvatting moet bewaren",
            init: "AGENTS.md schrijven: wat een agent over dit project moet weten",
            review: "De wijzigingen met een frisse blik laten bekijken",
            what_to_review: "een branch of commit om mee te vergelijken, of wat bekeken moet worden",
            status: "Model, grootte, kosten en instellingen van deze sessie",
            mcp: "De toolservers en wat elke server biedt",
            allow: "Toestaan",
            reject: "Weigeren",
            allow_edits: "Alle wijzigingen in deze sessie toestaan",
            allow_tool: "Deze tool in deze sessie toestaan",
            allow_command: "Precies dit commando in deze sessie toestaan",
            allow_address: "Dit adres toestaan",
            send_key: "De sleutel {key} en het gesprek naar {address} sturen",
            address_changed: "De modellenlijst heeft het gewijzigd. Het was {before}",
            address_is_new: "Deze aanbieder is nieuw in de modellenlijst.",
            other: "Anders",
            about_other: "Een ander antwoord, of een opmerking bij je keuze",
            several_questions: "Enkele keuzes zijn aan jou.",
            sign_in: "Aanbieders en sleutels",
        },
    ),
    (
        "pl",
        Words {
            language: "Język odpowiedzi",
            same_as_messages: "Taki jak w twoich wiadomościach",
            compact_at: "Podsumowanie przy",
            about_compact_at: "Kontekstu modelu albo przy {limit} tokenów",
            delegate: "Subagenci",
            about_delegate: "Czytają i szukają jednocześnie",
            suggestions: "Sugestie",
            about_suggestions: "Odgaduje twoją następną wiadomość: jedno małe zapytanie więcej",
            delegate_model: "Model subagentów",
            same_model: "Ten sam model",
            model: "Model",
            effort: "Wysiłek",
            usual_effort: "domyślny",
            no_key: "Nie znaleziono klucza lub modelu",
            choose_model: "Wybierz model",
            price: "{price} za 1 mln tokenów",
            local_price: "na tym komputerze",
            unknown_price: "cena nieznana",
            auto: "Auto",
            about_auto: "Pracuje samodzielnie w projekcie, pyta o to, co ważne",
            ask: "Pytaj",
            about_ask: "Pyta przed każdym poleceniem i każdą zmianą",
            edits: "Akceptuj zmiany",
            about_edits: "Samodzielnie zmienia pliki projektu, pyta przed każdym poleceniem",
            compact: "Podsumuj rozmowę teraz, aby zrobić miejsce",
            what_to_keep: "co podsumowanie ma zachować",
            init: "Napisz AGENTS.md: co agent musi wiedzieć o tym projekcie",
            review: "Zleć przejrzenie zmian świeżym okiem",
            what_to_review: "gałąź lub commit do porównania albo co sprawdzić",
            status: "Model, rozmiar, koszt i ustawienia tej sesji",
            mcp: "Serwery narzędzi i to, co każdy oferuje",
            allow: "Zezwól",
            reject: "Odmów",
            allow_edits: "Zezwól na wszystkie zmiany w tej sesji",
            allow_tool: "Zezwól na to narzędzie w tej sesji",
            allow_command: "Zezwól dokładnie na to polecenie w tej sesji",
            allow_address: "Zezwól na ten adres",
            send_key: "Wyślij klucz {key} i rozmowę na adres {address}",
            address_changed: "Lista modeli go zmieniła. Poprzedni adres: {before}",
            address_is_new: "Ten dostawca jest nowy na liście modeli.",
            other: "Inne",
            about_other: "Inna odpowiedź albo uwaga do twojego wyboru",
            several_questions: "Kilka decyzji należy do ciebie.",
            sign_in: "Dostawcy i klucze",
        },
    ),
    (
        "pt",
        Words {
            language: "Idioma das respostas",
            same_as_messages: "O das suas mensagens",
            compact_at: "Resumir em",
            about_compact_at: "Do contexto do modelo, ou ao chegar a {limit} tokens",
            delegate: "Subagentes",
            about_delegate: "Leem e pesquisam ao mesmo tempo",
            suggestions: "Sugestões",
            about_suggestions: "Adivinha sua próxima mensagem: uma pequena solicitação a mais",
            delegate_model: "Modelo dos subagentes",
            same_model: "O mesmo modelo",
            model: "Modelo",
            effort: "Esforço",
            usual_effort: "padrão",
            no_key: "Nenhuma chave ou nenhum modelo encontrado",
            choose_model: "Escolha um modelo",
            price: "{price} por 1 M de tokens",
            local_price: "neste computador",
            unknown_price: "preço desconhecido",
            auto: "Auto",
            about_auto: "Trabalha sozinho no projeto, pergunta o que importa",
            ask: "Perguntar",
            about_ask: "Pergunta antes de cada comando e de cada alteração",
            edits: "Aceitar alterações",
            about_edits: "Altera sozinho os arquivos do projeto, pergunta antes de cada comando",
            compact: "Resumir a conversa agora, para abrir espaço",
            what_to_keep: "o que o resumo deve manter",
            init: "Escrever AGENTS.md: o que um agente deve saber deste projeto",
            review: "Pedir uma revisão das alterações com um novo olhar",
            what_to_review: "um branch ou commit para comparar, ou o que revisar",
            status: "Modelo, tamanho, custo e configurações desta sessão",
            mcp: "Os servidores de ferramentas e o que cada um oferece",
            allow: "Permitir",
            reject: "Recusar",
            allow_edits: "Permitir todas as alterações nesta sessão",
            allow_tool: "Permitir esta ferramenta nesta sessão",
            allow_command: "Permitir este comando exato nesta sessão",
            allow_address: "Permitir este endereço",
            send_key: "Enviar a chave {key} e a conversa para {address}",
            address_changed: "A lista de modelos o alterou. Era {before}",
            address_is_new: "Este provedor é novo na lista de modelos.",
            other: "Outra",
            about_other: "Outra resposta, ou um comentário sobre sua escolha",
            several_questions: "Algumas escolhas são suas.",
            sign_in: "Provedores e chaves",
        },
    ),
    (
        "zh",
        Words {
            language: "回答语言",
            same_as_messages: "与你的消息相同",
            compact_at: "摘要时机",
            about_compact_at: "占模型上下文的比例，或达到 {limit} 个 token 时",
            delegate: "子智能体",
            about_delegate: "它们同时阅读和搜索",
            suggestions: "建议",
            about_suggestions: "预测你的下一条消息：多一次小请求",
            delegate_model: "子智能体的模型",
            same_model: "相同模型",
            model: "模型",
            effort: "推理强度",
            usual_effort: "默认",
            no_key: "未找到密钥或模型",
            choose_model: "选择模型",
            price: "每 100 万 token {price}",
            local_price: "在此电脑上",
            unknown_price: "价格未知",
            auto: "自动",
            about_auto: "在项目中自主工作，重要操作会先询问",
            ask: "询问",
            about_ask: "每次执行命令和修改前都会询问",
            edits: "接受修改",
            about_edits: "自主修改项目文件，每次执行命令前询问",
            compact: "立即总结对话，腾出空间",
            what_to_keep: "摘要必须保留的内容",
            init: "编写 AGENTS.md：智能体需要了解的项目信息",
            review: "以全新视角审查修改",
            what_to_review: "用于比较的分支或提交，或要查看的内容",
            status: "此会话的模型、大小、费用和设置",
            mcp: "工具服务器及其各自提供的内容",
            allow: "允许",
            reject: "拒绝",
            allow_edits: "在此会话中允许所有修改",
            allow_tool: "在此会话中允许此工具",
            allow_command: "在此会话中仅允许这条命令",
            allow_address: "允许此地址",
            send_key: "将密钥 {key} 和对话发送到 {address}",
            address_changed: "模型列表更改了该地址。原地址：{before}",
            address_is_new: "此提供商是模型列表中新增的。",
            other: "其他",
            about_other: "其他回答，或对你的选择的补充说明",
            several_questions: "有些选择需要你来决定。",
            sign_in: "提供商和密钥",
        },
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_language_of_windows_is_found_in_every_country_and_is_else_english() {
        let known = [
            (0x0409, "en"),
            (0x040c, "fr"),
            (0x0c0c, "fr"),
            (0x0407, "de"),
            (0x0c0a, "es"),
            (0x0410, "it"),
            (0x0411, "ja"),
            (0x0412, "ko"),
            (0x0413, "nl"),
            (0x0415, "pl"),
            (0x0416, "pt"),
            (0x0816, "pt"),
            (0x0804, "zh"),
            (0x0404, "zh"),
            // Swedish, and nothing.
            (0x041d, "en"),
            (0, "en"),
        ];
        for (windows, language) in known {
            assert_eq!(code(windows), language, "{windows:#x}");
        }
        assert_eq!(of("fr-CA").language, "Langue des réponses");
        for unknown in ["", "sv", "français"] {
            assert_eq!(of(unknown).language, ENGLISH.language);
        }
    }

    #[test]
    fn every_language_has_all_the_words_with_the_same_places_for_the_values() {
        let places = |text: &str| {
            let parts = text.split('{').skip(1).filter_map(|part| part.split('}').next());
            let mut parts: Vec<_> = parts.map(String::from).collect();
            parts.sort();
            parts
        };
        for (at, (code, words)) in ALL.iter().enumerate() {
            assert!(ALL[..at].iter().all(|(before, _)| before != code), "{code} is there twice");
            let mut same = Vec::new();
            for ((name, word), (_, english)) in words.all().into_iter().zip(ENGLISH.all()) {
                assert!(!word.trim().is_empty(), "{code}: {name}");
                assert_eq!(places(word), places(english), "{code}: {name}");
                if word == english {
                    same.push(name);
                }
            }
            // Words that another language can share with English.
            let shared = ["model", "effort", "auto", "suggestions"];
            assert!(*code == "en" || same.iter().all(|it| shared.contains(it)), "{code}: {same:?}");
        }
    }
}
