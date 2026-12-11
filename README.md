# AutoAnki

Windows tray app for adding English vocabulary to Anki with a Turkish translation and an English example.

Download autoanki.exe from the [latest Windows release](https://github.com/NeoAcar/auto-anki/releases/latest).

Press **Ctrl+Shift+F11** to add selected text. With no copied text, the same shortcut opens the word box. Type a term and press Enter, or click **OCR** to select an area on the screen.

Open Anki Desktop with [AnkiConnect](https://ankiweb.net/shared/info/2055492159), choose a deck in AutoAnki, select a provider, and save your settings. OCR runs on the machine and needs Windows English OCR support. Copying requires an app that supports Ctrl+C.

Download the dictionary data once from Settings. **Sözlük (Offline)** works as a standalone engine and automatically takes over if ChatGPT or Gemini fails. If an entry or example is missing, AutoAnki opens the card editor with any fields it could fill. Dictionary lookups are exact and the example search matches spelling, so their senses can differ. Phrases without a reviewed example open the editor.

The Rust rewrite stores its data separately from the WinForms app. Quit the WinForms app before assigning the same global shortcuts to both versions. Enable Windows startup from the executable's permanent location if desired.

To use an eligible [ChatGPT plan](https://developers.openai.com/siwc/token-sharing-open-source), select **ChatGPT aboneliği**, click **ChatGPT ile bağlan**, authorize in your browser, and save. AutoAnki uses the lowest-cost supported model available to the account, starting with GPT-6 Luna at reasoning effort none. The account's plan allowance applies, and AutoAnki protects its tokens with Windows DPAPI. For Google, select **Gemini API** and enter the key for an [AI Studio project](https://aistudio.google.com/docs/get-started).

## Build

From this directory on Windows x64 with the MSVC C++ Build Tools and WebView2 installed:

    cargo test --locked
    cargo build --locked --release

The executable is at target\release\autoanki.exe. It does not need .NET.

## Local language data

- [WikDict](https://www.wikdict.com/page/download), English–Turkish snapshot 2026-11. Wiktionary contributors via DBnary, Creative Commons Attribution-ShareAlike.
- [FreeDict](https://freedict.org/downloads/), English–Turkish 0.3. GNU GPL v2.0 or later. Used for entries missing from WikDict.
- [Tatoeba](https://tatoeba.org/en/downloads), English CC0 export. CC0 1.0.

The app downloads these separately from their publishers.
