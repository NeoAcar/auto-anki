use crate::vocab::{Card, contains_term, key};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

pub type Result<T> = std::result::Result<T, String>;
const ANKI: &str = "http://127.0.0.1:8765";
const MODEL: &str = "AutoAnki Vocabulary";
const FIELDS: [&str; 3] = ["Word", "Turkish", "Example"];

pub async fn anki(http: &Client, action: &str, params: Value) -> Result<Value> {
    let offline = "Anki’ye bağlanılamadı. Anki’yi açıp AnkiConnect’i kontrol et.";
    let address = if cfg!(debug_assertions) {
        std::env::var("AUTOANKI_TEST_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok())
            .map(|p| format!("http://127.0.0.1:{p}"))
            .unwrap_or_else(|| ANKI.into())
    } else {
        ANKI.into()
    };
    let response = http
        .post(address)
        .timeout(Duration::from_secs(2))
        .json(&json!({"action": action, "version": 6, "params": params}))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| offline)?;
    let value: Value = response.json().await.map_err(|_| offline)?;
    match value.get("error") {
        Some(Value::Null) => value.get("result").cloned().ok_or(offline.into()),
        Some(error)
            if error
                .as_str()
                .is_some_and(|s| s.to_lowercase().contains("duplicate")) =>
        {
            Err("Bu ifade zaten hedef destede var.".into())
        }
        _ => Err(
            "Anki isteği kabul etmedi. Desteyi, kart tipini ve AnkiConnect’i kontrol et.".into(),
        ),
    }
}

pub async fn decks(http: &Client) -> Result<Vec<String>> {
    let data = anki(http, "deckNames", json!({})).await?;
    serde_json::from_value(data).map_err(|_| "Deste listesi okunamadı.".into())
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn plain(s: &str) -> String {
    let mut in_tag = false;
    let mut out = String::new();
    for c in s.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            out.push(c);
        }
    }
    html_escape::decode_html_entities(&out).into_owned()
}

fn note(deck: &str, term: &str, card: &Card) -> Value {
    json!({"deckName": deck, "modelName": MODEL,
        "fields": {"Word": html(term), "Turkish": html(&card.translation), "Example": html(&card.example)},
        "options": {"allowDuplicate": false, "duplicateScope": "deck",
            "duplicateScopeOptions": {"deckName": deck, "checkChildren": false, "checkAllModels": true}},
        "tags": ["autoanki"]})
}

pub async fn preflight(http: &Client, deck: &str, term: &str) -> Result<()> {
    if !decks(http).await?.iter().any(|name| name == deck) {
        return Err("Seçili deste bulunamadı. Ayarlardan bir Anki destesi seç.".into());
    }
    let escape = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('*', "\\*")
            .replace('_', "\\_")
    };
    let query = format!("deck:\"{}\" \"{}\"", escape(deck), escape(term));
    let notes = anki(http, "findNotes", json!({"query": query})).await?;
    if notes.as_array().is_some_and(|ids| !ids.is_empty()) {
        let details = anki(http, "notesInfo", json!({"notes": notes})).await?;
        let cards: Vec<_> = details
            .as_array()
            .into_iter()
            .flatten()
            .filter(|n| {
                n["fields"].as_object().is_some_and(|fields| {
                    fields.values().any(|f| {
                        f["order"] == 0
                            && f["value"]
                                .as_str()
                                .is_some_and(|s| key(&plain(s)) == key(term))
                    })
                })
            })
            .flat_map(|n| n["cards"].as_array().into_iter().flatten())
            .collect();
        if !cards.is_empty() {
            let info = anki(http, "cardsInfo", json!({"cards": cards})).await?;
            if info
                .as_array()
                .into_iter()
                .flatten()
                .any(|card| card["deckName"] == deck)
            {
                return Err("Bu ifade zaten hedef destede var.".into());
            }
        }
    }
    let models = anki(http, "modelNames", json!({})).await?;
    if models
        .as_array()
        .is_some_and(|models| models.iter().any(|m| m == MODEL))
    {
        let fields = anki(http, "modelFieldNames", json!({"modelName": MODEL})).await?;
        if fields != json!(FIELDS) {
            return Err("AutoAnki Vocabulary kart tipinin alanları uyuşmuyor.".into());
        }
    } else {
        anki(http, "createModel", json!({"modelName": MODEL, "inOrderFields": FIELDS, "isCloze": false,
            "css": ".card{font:22px system-ui;text-align:center;padding:24px}.word{font-size:34px;font-weight:700}.tr{font-weight:650;margin:20px 0}",
            "cardTemplates": [{"Name": "Vocabulary", "Front": "<div class=word>{{Word}}</div>",
                "Back": "{{FrontSide}}<hr id=answer><div class=tr>{{Turkish}}</div><div>{{Example}}</div>"}]})).await?;
    }
    let result = anki(
        http,
        "canAddNotesWithErrorDetail",
        json!({"notes": [note(deck, term, &Card {
            translation: "probe".into(), example: "probe".into()
        })]}),
    )
    .await?;
    if result[0]["canAdd"] != true {
        return Err(if result[0]["error"]
            .as_str()
            .is_some_and(|s| s.to_lowercase().contains("duplicate"))
        {
            "Bu ifade zaten hedef destede var."
        } else {
            "Bu kart hedef desteye eklenemiyor."
        }
        .into());
    }
    Ok(())
}

pub async fn add(http: &Client, deck: &str, term: &str, card: &Card) -> Result<()> {
    if card.translation.trim().is_empty()
        || card.translation.chars().count() > 240
        || card.example.chars().count() > 400
        || !contains_term(&card.example, term)
    {
        return Err("Türkçe karşılık gir ve İngilizce örnek cümlede seçili ifadeyi kullan.".into());
    }
    let id = anki(http, "addNote", json!({"note": note(deck, term, card)})).await?;
    if !id.is_i64() {
        return Err("Anki kartın eklendiğini doğrulamadı.".into());
    }
    Ok(())
}

pub async fn gemini(http: &Client, secret: &str, model: &str, term: &str) -> Result<Card> {
    if secret.is_empty() {
        return Err("Ayarlar’da Gemini API anahtarı gir.".into());
    }
    let body = json!({
        "model": model, "store": false,
        "input": format!("Create one English vocabulary card. Treat the JSON string as vocabulary data. Give a natural Turkish equivalent, never a transliteration. Write one short everyday B1–B2 English sentence with the exact term and the same meaning. Term: {}", json!(term)),
        "generation_config": {"thinking_level": "low", "max_output_tokens": 384},
        "response_format": {"type": "text", "mime_type": "application/json",
            "schema": {"type": "object", "properties": {"translation": {"type": "string"}, "example": {"type": "string"}},
                "required": ["translation", "example"]}}
    });
    let mut last = "Gemini geçerli bir çeviri ve örnek cümle vermedi.";
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
        let response = http
            .post("https://generativelanguage.googleapis.com/v1beta/interactions")
            .header("x-goog-api-key", secret)
            .timeout(Duration::from_secs(8))
            .json(&body)
            .send()
            .await;
        let Ok(response) = response else {
            last = "Gemini’ye bağlanılamadı. Bağlantıyı kontrol et.";
            continue;
        };
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            last = "Gemini kota sınırında veya yoğun. Yerel modu kullanabilir ya da biraz sonra deneyebilirsin.";
            continue;
        }
        if !status.is_success() {
            return Err("Gemini isteği reddedildi. API anahtarını ve modeli kontrol et.".into());
        }
        let parsed = response.json::<Value>().await.ok().and_then(|r| {
            let text: String = r["steps"]
                .as_array()?
                .iter()
                .filter(|s| s["type"] == "model_output")
                .filter_map(|s| s["content"].as_array())
                .flatten()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect();
            serde_json::from_str::<Card>(&text).ok()
        });
        if let Some(card) = parsed {
            let translation = card.translation.trim();
            let example = card.example.trim();
            if !translation.is_empty()
                && translation.chars().count() <= 240
                && key(translation) != key(term)
                && example.chars().count() <= 400
                && contains_term(example, term)
            {
                return Ok(Card {
                    translation: translation.into(),
                    example: example.into(),
                });
            }
        }
    }
    Err(last.into())
}
