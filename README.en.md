![Umayado: sound waves flow into an ear and come out as digital data](docs/assets/hero.webp)

[![CI](https://github.com/motoki-kentaro/Umayado/actions/workflows/ci.yml/badge.svg)](https://github.com/motoki-kentaro/Umayado/actions/workflows/ci.yml)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Rust 1.92+](https://img.shields.io/badge/Rust-1.92%2B-orange?logo=rust)](Cargo.toml)
![Linux](https://img.shields.io/badge/Linux-aarch64%20%7C%20x86__64-333333?logo=linux&logoColor=white)
![Raspberry Pi 5](https://img.shields.io/badge/Raspberry%20Pi-5-C51A4A?logo=raspberrypi&logoColor=white)

[日本語](README.md)

# Umayado (厩戸)

- **Call it by a name you choose.** There is no fixed wake word
- **It is light.** About 10% of one CPU core on a Raspberry Pi 5
- **Audio stays with you.** Everything runs locally unless you set up a destination yourself

> December 24, 2026, 2:19:41 — Umayado hears its first voice.
>
> Same day, 12:20:25 — for the first time, a call turns on the light.

Umayado is a Japanese voice engine that hears when you call it by the name you gave it, and cuts out the words that follow.
It runs on the CPU alone and is written in Rust.

It is named after Prince Umayado (Prince Shōtoku), who is said to have understood ten people speaking at once.
The aim is to pick out only the words meant for it from all the voices and sounds in a room.

**Work in progress.** Today it can hear a registered call plus name (for example "Ōi Muse"; *ōi* is Japanese for "hey"),
cut out and save what you say next, and pass it to any program through hooks.
It does not interpret speech. That is up to the program you pass it to.
Turning the phrase into text on the device is **experimental**, off by default, and installed only if you ask for it ([docs/dictation.md](docs/dictation.md), in Japanese).
In a test with the TV on, 16 of 23 phrases came out fully correct. One of the 23 may have been misread by the speaker (16 of 22 without it). On another day, short commands such as "turn on the light" were read correctly in 14 of 16 recordings with the TV off, and 1 of 4 with it on. It has not been checked with other speakers or microphones, or on machines other than the Raspberry Pi 5.

You register your own voice. How often it reacts to people who are not registered has not been measured.
The setup prompts and command output are in Japanese.

## Installing with an AI assistant

[docs/install-prompt.md](docs/install-prompt.md) (in Japanese) is a prompt you can give to your own AI, such as Muse. It is the latest version; older copies should defer to it.
Sending your voice to Muse requires a paired Muse Gadget on the same machine. **Without one, the installation is complete once your name is detected.**

## Principle

**When in doubt, ignore.** Missing a call is acceptable. Acting by mistake is not.
The worst failure is a switch flipping by itself because of something said on TV.

## Goals and status

| | Goal | Status (2026-12-25) |
|---|---|---|
| False triggers | 0 in 24 hours with the TV on | In about 24 hours, **0 false sends to Muse and 7 false detections of the name**. 5 were stopped by a second check that looks for the name in the transcribed text ([docs/hooks.md](docs/hooks.md), in Japanese; only when transcription is used), and 2 ended because no speech followed. Without that check, those 5 would have been sent. One home only ([details](docs/tuning.md#誤作動の-24-時間計測), in Japanese) |
| Missed calls | At most 1 in 10 (registered speaker, TV muted) | **Not met.** 2 of 12 calls missed on recordings from another day (TV off) |
| Response | Within 300 ms from the end of the name to detection | **Not met.** Median 0.52 s, maximum 0.79 s in the previous version. Not measured in the current version |

The voice tests used one speaker, the developer, and a different name the developer had chosen (*ōi* plus a four-mora name).
The following results come from recordings that were also used to tune the settings.

- The name followed by a command: 5 of 5 were cut out. The name alone: 10 of 10 were discarded
- *Ōi* followed by similar-sounding words: 1 of 5 triggered by mistake
- The name or similar words without *ōi*: 7 of 31 triggered
- From the end of speech to deciding that it ended: 0.75–0.80 s
- Uses about 10% of one CPU core and about 43 MB of memory on a Raspberry Pi 5

On recordings from another day (2026-12-25), not used for tuning and scored once:

- 13 of 15 calls were detected (10 of 12 with the TV off, 3 of 3 with it on)
- None of 5 phrases that were not calls, such as similar-sounding words, triggered it

Results for other voices and other names are unknown.

## Requirements

- Linux on 64-bit ARM (aarch64) or x86_64, with glibc (musl systems such as Alpine do not work)
- For a Raspberry Pi, model 4 or later is recommended

  | Model | Status |
  |---|---|
  | Raspberry Pi 4, 5 | Recommended |
  | Raspberry Pi 3 | Not checked |
  | Raspberry Pi Zero family (including Zero 2 W) | **Not supported** |

  On-device transcription (experimental) uses up to about 840 MB of memory together with the listener (measured on a Raspberry Pi 5). That does not fit in the 512 MB of a Zero 2 W,
  and leaves little room on 1 GB models. Listening for the name alone takes about 43–48 MB, but it has not been tried on the Zero family and there are no plans to support it

  Environments checked:

  | Environment | What was checked |
  |---|---|
  | Raspberry Pi 5, Debian 13 based (glibc 2.41) | Works, including listening through a microphone |
  | Raspberry Pi 4, Debian 13 (trixie) | Reported by a user: listening through a microphone via PipeWire works, at about 23% of one CPU core and 48 MB of memory |
  | Debian 12 / Raspberry Pi OS bookworm (glibc 2.36) | Detection from recordings works in an environment assembled from its packages. **Not checked on a real machine** |
  | x86_64 (Ubuntu 24.04, glibc 2.39) | Build, tests, and detection from a recording. **Not checked with a physical microphone** (capture from a virtual PipeWire microphone works) |

  Judging from the versions the files ask for, glibc 2.28 or later should work
- A microphone visible to ALSA. For audio that goes through PipeWire, such as a phone used as a microphone, choose "PipeWire Sound Server" in `setup`; it records from the default input (requires `pipewire-alsa`)
- Access to GitHub during installation. No network is needed after that

Rust is not required: a prebuilt binary is downloaded from [Releases](https://github.com/motoki-kentaro/Umayado/releases).
Only if you build it yourself (`./install.sh --build`) do you need Rust 1.92 or later, a C linker (such as gcc), pkg-config, the ALSA development files and access to crates.io.

## Installation

```
./install.sh        # downloads the prebuilt binary into ~/.local/bin; asks before installing anything missing
umayado setup       # microphone, name, voice registration (5 takes), trial, autostart
```

If there is no prebuilt binary for this version yet, or it cannot be downloaded, `install.sh` builds from source instead.
If you changed the source, build it with `./install.sh --build`.

You can stop `setup` at any time and run the same command to continue. To redo a step, use for example `umayado setup --redo enroll`.

**Right after installation**, Umayado runs with a strict provisional threshold, so it misses more calls: on one developer's recordings, an estimated 6 in 10 calls got through at the first try. If it does not react, call again within 10 seconds.
Once it has heard 30 minutes of voices or other sounds in the room (quiet minutes do not count), it sets the threshold for your room, once.
Calls that never got through cannot be told apart from room sounds and can keep the threshold strict. To correct it, list recordings in `data/heard/marks.tsv` as `file<TAB>real` or `file<TAB>false`.
To set the threshold first instead, run `umayado setup --redo calibrate` and let it listen to the room for 30 minutes.

Two files are not included. `install.sh` shows the source, size and license, and downloads them only if you agree.

- The inference library: Microsoft's official ONNX Runtime 1.28.3 (8–9 MB)
- The model that turns voice into numbers (2.4 MB)

Only this version of ONNX Runtime is accepted, because the official Linux builds from 1.29 on have a feature that sends usage data to Microsoft turned on by default.

- Settings, registered voices and captured audio are kept in `~/.local/share/umayado`
- Audio around each detection is kept for 7 days (up to 1 GB in total). It may contain household sounds and conversations, so handle it with care
- By default, nothing is sent anywhere

If you enabled autostart:

```
journalctl --user -u umayado -f              # watch
systemctl --user disable --now umayado       # stop
```

Connecting to Muse is optional. `tools/muse/setup.sh` guides you through it.
You can also choose to send only text transcribed on the device instead of your voice (experimental). The text is sent only if it also starts with something that sounds like the registered name.
On existing recordings of one speaker, this check wrongly stopped 0 of 46 real calls with a four-mora name and 2 of 27 with "Ōi Muse". It has not been checked on another day or with other speakers.
**Once enabled, sounds from your room are also sent to Muse whenever Umayado mishears.**

### Ignoring quiet sounds (off by default)

Three settings ignore sounds that are too quiet, for when a TV across the room triggers the name or gets appended to your phrase.
They compare in dB with your enrolled voice, or with the call you just made. They do not help when the TV is as loud as you are, or with a microphone that adjusts its own gain.
`umayado levels` shows, from your own recordings, how many would be dropped at each value. See [docs/tuning.md](docs/tuning.md) (in Japanese); you can hand it to your AI assistant.

## How it works

1. Capture audio from the USB microphone and convert it to 16 kHz mono
2. Remove low rumble with a 100 Hz high-pass filter
3. Turn the last 2 seconds into embeddings and compare them with the registered voice using DTW (dynamic time warping)
4. Report a detection when the distance is below the threshold. The threshold is set for each registration from the everyday sound of the room (a strict provisional value is used until then)
5. If speech follows the name, cut it out up to its end, save it and notify the hooks

## Roadmap

- [x] v0.1 Ears: capture, recording, features
- [x] v0.2 Name: detecting the registered call
- [x] v0.3 Cutting out: the words after the name
- [x] v0.4 Connections: hooks, sending to Muse (optional)
- [ ] v1.0: long-term measurement of false triggers, release

## Built with

- Embedding model: Google's [speech_embedding](https://www.kaggle.com/models/google/speech-embedding) (Apache 2.0), converted to ONNX by local-wake
- Inference: [ONNX Runtime](https://onnxruntime.ai/) 1.28.3 (through [ort](https://github.com/pykeio/ort))

## Hooks

When it hears the name, cuts out what follows and so on, Umayado can start any program or send an HTTP request.
Use this for transcription or home control. See [docs/hooks.md](docs/hooks.md) (in Japanese).

To pause listening, for example during a call, create `$XDG_RUNTIME_DIR/umayado-pause`; delete it to resume. While it exists, Umayado releases the microphone and saves nothing.

### Ideas for hooks

- Blink an LED strip connected to the device while it is listening (addressable LEDs look even better)
  … start on `wake`, stop on `utterance` and `name_only`
- Play a sound you prepared when it has finished listening … play on `utterance`

Let your imagination run wild!

This example plays a prepared sound. Add it to `~/.local/share/umayado/umayado.toml` and restart Umayado.

```toml
[[hook]]
name = "chime"
on = ["utterance"]
run = ["aplay", "-q", "/home/you/sounds/ok.wav"]
mute_s = 3.0   # seconds to ignore the name after playback starts
```

Make `mute_s` slightly longer than the sound, so that Umayado does not react to its own speaker.

## Reports

Please tell us whether it worked in [Issues](https://github.com/motoki-kentaro/Umayado/issues/new/choose). Issues are public: leave out names, addresses, IP addresses and side chat IDs, and do not attach recordings.

## License

[MIT License](LICENSE). Licenses of the components and the model are listed in [THIRD_PARTY.md](THIRD_PARTY.md) (in Japanese).

The hero image was generated with Google Gemini.
