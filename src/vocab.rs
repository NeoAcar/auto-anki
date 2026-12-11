use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read},
    path::Path,
    sync::Mutex,
    time::Duration,
};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

type Result<T> = std::result::Result<T, String>;
const DICTIONARY: &str =
    "https://download.freedict.org/dictionaries/eng-tur/0.3/freedict-eng-tur-0.3.src.tar.xz";
const DICTIONARY_SHA: &str = "48f65bbe0be36c49498aa29e67d268532ad40ab1b4d7f2767f859eaa915491b33b62b498053052368fa839b77116c6b668f61879ee0113d1f409e6f4f45257a3";
const WIKDICT: &str = "https://download.wikdict.com/dictionaries/sqlite/2_2026-11/en-tr.sqlite3";
const WIKDICT_SHA: &str = "9d7af17fcdfb9dedd313159373ef831f19c4ec1dd3753ed6ff54edeb80948fd5ec87deb21889e361dc188b211cb5d50ad486729c80230072c4da525619de346b";
const EXAMPLES: &str =
    "https://downloads.tatoeba.org/exports/per_language/eng/eng_sentences_CC0.tsv.bz2";

#[derive(Debug, Serialize, Deserialize)]
pub struct Card {
    pub translation: String,
    pub example: String,
}

pub fn term(input: &str) -> Result<String> {
    let text = input
        .trim()
        .trim_matches(|c: char| c.is_whitespace() || ".,!?:;\"'“”‘’«»()[]…".contains(c));
    if !text.chars().any(char::is_alphabetic)
        || text.chars().any(|c| c.is_control() && !c.is_whitespace())
    {
        return Err("İngilizce bir kelime veya kısa ifade seç.".into());
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.graphemes(true).count() > 120 || text.split_whitespace().count() > 12 {
        return Err("En fazla 12 kelime ve 120 karakter seç.".into());
    }
    Ok(text)
}

pub fn key(input: &str) -> String {
    input
        .nfkc()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            '’' | '‘' => '\'',
            '‐' | '‑' => '-',
            _ => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '\'' | '-')
}

fn contains(sentence: &str, term: &str) -> bool {
    sentence.match_indices(term).any(|(start, _)| {
        !sentence[..start].chars().next_back().is_some_and(word_char)
            && !sentence[start + term.len()..]
                .chars()
                .next()
                .is_some_and(word_char)
    })
}

pub fn contains_term(sentence: &str, term: &str) -> bool {
    contains(&key(sentence), &key(term))
}

pub struct Lexicon {
    translations: HashMap<String, Vec<String>>,
    examples: Vec<(String, String)>,
    index: HashMap<String, Vec<usize>>,
}

fn archive(path: &Path, name: &str, url: &str, sha: Option<&str>, limit: usize) -> Result<Vec<u8>> {
    let file = path.join(name);
    let valid = |bytes: &[u8]| {
        bytes.len() <= limit
            && !bytes.is_empty()
            && sha.is_none_or(|expected| format!("{:x}", Sha512::digest(bytes)) == expected)
    };
    if let Ok(bytes) = std::fs::read(&file)
        && valid(&bytes)
    {
        return Ok(bytes);
    }
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|_| "Yerel veri indirme bağlantısı kurulamadı.")?;
    let response = http
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|_| "Yerel veri indirilemedi. İnternet bağlantısını kontrol edip tekrar dene.")?;
    let mut bytes = Vec::new();
    response
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Yerel veri dosyası okunamadı.")?;
    if !valid(&bytes) {
        return Err("Yerel veri dosyasının doğrulaması başarısız.".into());
    }
    std::fs::create_dir_all(path).map_err(|_| "Yerel veri klasörü oluşturulamadı.")?;
    let temporary = file.with_extension("download");
    std::fs::write(&temporary, &bytes)
        .and_then(|_| std::fs::rename(&temporary, file))
        .map_err(|_| "Yerel veri dosyası kaydedilemedi.")?;
    Ok(bytes)
}

impl Lexicon {
    pub fn files_exist(path: &Path) -> bool {
        ["wikdict.sqlite3", "freedict.tar.xz", "sentences.tsv.bz2"]
            .iter()
            .all(|name| path.join(name).is_file())
    }

    pub fn load_or_download(path: &Path) -> Result<Self> {
        archive(
            path,
            "wikdict.sqlite3",
            WIKDICT,
            Some(WIKDICT_SHA),
            16 * 1024 * 1024,
        )?;
        archive(
            path,
            "freedict.tar.xz",
            DICTIONARY,
            Some(DICTIONARY_SHA),
            8 * 1024 * 1024,
        )?;
        archive(path, "sentences.tsv.bz2", EXAMPLES, None, 16 * 1024 * 1024)?;
        Self::cached(path)
    }

    pub fn cached(path: &Path) -> Result<Self> {
        let verified = |name: &str, expected: &str| {
            let data = std::fs::read(path.join(name))
                .map_err(|_| "Önce ayarlardan yerel veriyi indir.")?;
            if format!("{:x}", Sha512::digest(&data)) != expected {
                return Err("Sözlük dosyası bozuk. Ayarlardan yerel veriyi tekrar indir.");
            }
            Ok(data)
        };
        let dict = verified("freedict.tar.xz", DICTIONARY_SHA)?;
        verified("wikdict.sqlite3", WIKDICT_SHA)?;
        let corpus = std::fs::read(path.join("sentences.tsv.bz2"))
            .map_err(|_| "Önce ayarlardan yerel veriyi indir.")?;
        Self::parse(&path.join("wikdict.sqlite3"), &dict, &corpus)
    }

    fn parse(wikdict: &Path, dict: &[u8], corpus: &[u8]) -> Result<Self> {
        let mut archive = tar::Archive::new(xz2::read::XzDecoder::new(dict));
        let mut xml = String::new();
        for file in archive.entries().map_err(|_| "Sözlük arşivi okunamadı.")? {
            let file = file.map_err(|_| "Sözlük arşivi okunamadı.")?;
            if file.path().ok().as_deref() == Some(Path::new("eng-tur/eng-tur.tei")) {
                file.take(32 * 1024 * 1024)
                    .read_to_string(&mut xml)
                    .map_err(|_| "Sözlük metni okunamadı.")?;
                break;
            }
        }
        let doc = roxmltree::Document::parse(&xml).map_err(|_| "Sözlük verisi geçersiz.")?;
        let mut translations = wikdict_translations(wikdict)
            .map_err(|_| "WikDict verisi okunamadı. Ayarlardan yerel veriyi tekrar indir.")?;
        for entry in doc.descendants().filter(|node| node.has_tag_name("entry")) {
            let values: Vec<_> = entry
                .descendants()
                .filter(|x| {
                    x.has_tag_name("quote")
                        && x.parent()
                            .is_some_and(|p| p.attribute("type") == Some("trans"))
                })
                .filter_map(|x| x.text())
                .filter_map(|x| {
                    let value = x.split(". ").next()?.trim().trim_end_matches('.');
                    (value.chars().any(char::is_alphabetic)
                        && value.chars().count() <= 80
                        && !value.starts_with('(')
                        && !value.contains(')'))
                    .then(|| value.to_owned())
                })
                .collect();
            if values.is_empty() {
                continue;
            }
            for orth in entry
                .descendants()
                .filter(|x| x.has_tag_name("orth"))
                .filter_map(|x| x.text())
            {
                translations
                    .entry(key(orth))
                    .or_insert_with(|| values.iter().take(3).cloned().collect());
            }
        }
        let mut examples = Vec::new();
        let mut index: HashMap<String, Vec<usize>> = HashMap::new();
        let input = BufReader::new(bzip2::read::BzDecoder::new(corpus).take(64 * 1024 * 1024));
        for line in input.lines() {
            let line = line.map_err(|_| "Örnek cümle dosyası okunamadı.")?;
            let text = line.split('\t').nth(2).unwrap_or("").trim();
            let count = text.split_whitespace().count();
            if !(5..=16).contains(&count)
                || !text.ends_with(['.', '?', '!'])
                || text.contains(['<', '>', '“', '"'])
            {
                continue;
            }
            let i = examples.len();
            let normalized = key(text);
            for token in normalized
                .split(|c: char| !word_char(c))
                .filter(|word| !word.is_empty())
            {
                let postings = index.entry(token.to_owned()).or_default();
                if postings.last() != Some(&i) {
                    postings.push(i);
                }
            }
            examples.push((text.to_owned(), normalized));
        }
        if translations.is_empty() || examples.is_empty() {
            return Err("Yerel veri paketi boş.".into());
        }
        Ok(Self {
            translations,
            examples,
            index,
        })
    }

    pub fn lookup(&self, input: &str) -> Result<Card> {
        let term = key(input);
        if let Some(card) = reviewed_entry(&term) {
            return Ok(card);
        }
        let values = self.translations.get(&term)
            .ok_or("Bu ifade yerel sözlükte yok. API seçeneğini kullanabilir veya kartı elle tamamlayabilirsin.")?;
        // For phrases, matching the words alone does not establish the intended sense.
        let example = if term.contains(' ') {
            String::new()
        } else {
            self.example(input).unwrap_or_default()
        };
        Ok(Card {
            translation: values
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join(" · "),
            example,
        })
    }

    pub fn example(&self, input: &str) -> Option<String> {
        let term = key(input);
        let postings = term
            .split(|c: char| !word_char(c))
            .filter(|x| !x.is_empty())
            .map(|x| self.index.get(x).map(Vec::as_slice).unwrap_or(&[]))
            .min_by_key(|x| x.len())?;
        postings
            .iter()
            .map(|&i| &self.examples[i])
            .filter(|(_, normalized)| contains(normalized, &term))
            .min_by_key(|(sentence, _)| sentence.split_whitespace().count().abs_diff(9))
            .map(|(text, _)| text.clone())
    }
}

fn reviewed_entry(term: &str) -> Option<Card> {
    let (translation, example) = match term {
        "apple" => ("elma", "She sliced an apple for her afternoon snack."),
        "tractable" => (
            "yönetilebilir · başa çıkılabilir",
            "Breaking the task into steps made it more tractable.",
        ),
        "take off" => (
            "havalanmak",
            "The plane will take off as soon as the runway is clear.",
        ),
        "ephemeral" => (
            "geçici · kısa ömürlü",
            "The rainbow was beautiful but ephemeral.",
        ),
        "ubiquitous" => (
            "her yerde bulunan · yaygın",
            "Smartphones have become ubiquitous in modern life.",
        ),
        _ => return None,
    };
    Some(Card {
        translation: translation.into(),
        example: example.into(),
    })
}

fn wikdict_translations(path: &Path) -> rusqlite::Result<HashMap<String, Vec<String>>> {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = db.prepare(
        "SELECT written_rep, trans_list FROM simple_translation ORDER BY rel_importance DESC",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut result = HashMap::new();
    for row in rows {
        let (word, values) = row?;
        let values = values
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 80)
            .take(3)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if !values.is_empty() {
            result.entry(key(&word)).or_insert(values);
        }
    }
    Ok(result)
}

pub fn dpapi_secret(path: &Path, value: Option<&str>) -> Result<Option<String>> {
    use windows::{
        Win32::{
            Foundation::{HLOCAL, LocalFree},
            Security::Cryptography::{
                CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
            },
        },
        core::PCWSTR,
    };
    let mut bytes = match value {
        Some(value) => value.as_bytes().to_vec(),
        None => match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("Windows anahtar deposu okunamadı.".into()),
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(|_| "Anahtar çok uzun.")?,
        pbData: bytes.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let flags = CRYPTPROTECT_UI_FORBIDDEN;
        let result = if value.is_some() {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, flags, &mut output)
        } else {
            CryptUnprotectData(&input, None, None, None, None, flags, &mut output)
        };
        bytes.fill(0);
        result.map_err(|_| "Windows anahtar deposuna erişilemedi.")?;
        let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = if value.is_some() {
            crate::write_atomic(path, buffer).map(|_| None)
        } else {
            String::from_utf8(buffer.to_vec())
                .map(Some)
                .map_err(|_| "Kayıtlı anahtar okunamadı.".to_owned())
        };
        buffer.fill(0);
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        result
    }
}

pub type SharedLexicon = Mutex<Option<Lexicon>>;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_full_words_and_keeps_spelling() {
        assert_eq!(term("“  Rock’n’roll \n ”").unwrap(), "Rock’n’roll");
        assert!(contains(&key("It's up to you."), "up to"));
        assert!(!contains("a cart on the street", "art"));
        assert!(!contains("well-known", "known"));
        assert!(term(&"word ".repeat(13)).is_err());
    }

    #[test]
    fn reviewed_phrases_pair_the_translation_with_the_example() {
        let card = reviewed_entry("take off").unwrap();
        assert_eq!(card.translation, "havalanmak");
        assert!(contains_term(&card.example, "take off"));
        assert!(card.example.contains("plane"));
    }
}
