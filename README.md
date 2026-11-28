# 听记 Tingji

开源、本地优先、轻量的会议录音与转写工具。录音 / 导入音视频 → 转写 → AI 总结，数据只留在本机。

## 特点

- **双模式转写**：本地 Whisper 模型（App 内一键下载，Metal 加速，完全离线），或任意 OpenAI 兼容的云端转写 API（OpenAI、Groq、硅基流动等）。
- **双模式总结**：本机 Ollama / LM Studio，或任意 OpenAI 兼容大模型（DeepSeek、通义、OpenAI…），也支持 Anthropic Claude。
- **轻量**：Tauri 2 + Rust，安装包约十几 MB；模型按需下载。
- **隐私**：录音、转录、设置都在本机数据目录；API Key 存在系统钥匙串。
- **录线上会议**：同时录麦克风和系统声音（macOS 14.6+ Core Audio Process Tap，不进机器人、不需要屏幕录制权限），两路按时间对齐混音，并分轨保存。
- 支持 MP3 / WAV / M4A / FLAC / OGG / MP4 / MOV / MKV 等；导出 Markdown / SRT / VTT / TXT。
- 国内网络可切换 hf-mirror 镜像下载模型。

## 开发

需要 Rust、Node.js、CMake（编译 whisper.cpp）。录系统声音需要 macOS 14.6+。

```bash
npm install
npm run tauri dev      # 开发
npm run tauri build    # 打包
```

本地转写测试：

```bash
cd src-tauri
TINGJI_TEST_MODEL=/path/ggml-base.bin TINGJI_TEST_AUDIO=/path/a.m4a cargo test --lib -- --ignored --nocapture
```

## 结构

```
src-tauri/src/
  audio.rs       解码任意音视频 → 16kHz 单声道
  recorder.rs    麦克风 + 系统声音录音（cpal / Process Tap），时钟对齐
  models.rs      模型目录、下载（进度/取消/镜像）
  transcribe.rs  本地 whisper.cpp / 云端 API（长音频自动切片）
  llm.rs         总结（OpenAI 兼容 / Anthropic）
  store.rs       转录记录（JSON 文件）
  settings.rs / secrets.rs
src/             React + Tailwind 界面
```

## 路线图

- [x] 系统声音采集（Core Audio Process Tap）
- [ ] 说话人区分：先用分轨区分「我 / 对方」，再做多人（sherpa-onnx diarization）
- [ ] SenseVoice 等中文更强的本地模型
- [ ] 实时字幕、对整个资料库问答、MCP
- [ ] 长转录稿分段总结

## License

待定（建议 MIT）
