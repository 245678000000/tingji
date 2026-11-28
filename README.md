<h1 align="center">Tingji · 听记</h1>

<p align="center">Record meetings, transcribe audio locally, and turn conversations into notes on macOS.</p>

<p align="center">
  <strong>English</strong> · <a href="./README.zh-CN.md">简体中文</a> · <a href="https://github.com/245678000000/tingji/releases/tag/v0.1.0">Download for macOS</a>
</p>

## Highlights

- **Record a meeting or import a file.** Capture microphone and system audio together, or import an existing audio or video file.
- **Transcribe without uploading audio.** Download a Whisper model in the app and transcribe offline, or configure a cloud transcription API instead.
- **See who said what.** When recording both audio sources, Tingji separates microphone audio from system audio. An optional speaker model can distinguish speakers in imported files and single-source recordings.
- **Turn transcripts into meeting notes.** Generate an optional AI summary with a local or cloud service. Export to Markdown, plain text, SRT, or VTT.

![Tingji showing an AI-generated summary for a sample meeting](./docs/screenshots/summary.png)

## How it works

```text
┌──────────────────┐     ┌────────────────┐     ┌────────────┐
│ Record or import │────▶│ Transcription  │────▶│ Transcript │
└──────────────────┘     │ Local or cloud │     └─┬───────┬──┘
                         └────────────────┘       │       │
                                                  │       ▼
                                                  │   ┌────────────┐
                                                  │   │ AI summary │
                                                  │   │ Optional   │
                                                  │   └────────────┘
                                                  ▼
                                             ┌────────┐
                                             │ Export │
                                             └────────┘
```

Markdown export includes the summary when one is available. With local transcription, audio stays on your Mac during transcription. If you choose cloud transcription or summarization, the app sends audio or transcript text, respectively, to the service you configure.

## Quick Install

1. Download `Tingji_0.1.0_aarch64.dmg` from the [v0.1.0 preview release](https://github.com/245678000000/tingji/releases/tag/v0.1.0).
2. Open the DMG and drag **听记** into **Applications**.

The preview requires an Apple silicon Mac running macOS 14.6 or later. The installer has not been notarized by Apple, so macOS may block the first launch.

## Quick Start

1. Open **模型** (Models) and download a Whisper transcription model. Wait for the download to finish.
2. Open **录音与导入** (Record & Import) and drop in a short audio or video file. To record instead, click the record button, then **结束并转写** (Stop & Transcribe).
3. Open the finished transcript. Use **导出** (Export) to save it in your preferred format.

To generate meeting notes, configure an AI service under **设置 → AI 总结** (Settings → AI Summary), then click **生成总结** (Generate Summary) from the transcript's summary tab.
