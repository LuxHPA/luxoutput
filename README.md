# LuxOutput

The native audio output of [Lux High Precision Audio](https://luxhpa.github.io): a Rust library that lists the output
devices, detects the formats they support and opens them at the exact sample rate and format of the stream. It supports
ALSA, CoreAudio, OSS, WASAPI, ASIO and Android. LuxPlayer and LuxDroid use it for playback.

For downloads and the user guide, see [luxhpa.github.io](https://luxhpa.github.io).

[include/luxoutput.h](include/luxoutput.h) is the C interface of the library. `LuxHPA.Output` is its .NET binding.

## Build

`luxplayer` and `luxdroid` reference the binding by relative path, so clone this repository next to them. The build
requires Rust with `cargo` and the .NET 10 SDK. On Linux, it also requires a C compiler and the alsa-lib headers. The
.NET build runs `cargo` automatically.

```sh
git clone https://github.com/LuxHPA/luxoutput.git
dotnet build luxoutput/LuxOutput.slnx -c Release
cargo test --workspace --manifest-path luxoutput/Cargo.toml
```

The `asio` feature, or `-p:LuxOutputAsio=true` on the .NET build, adds ASIO support on Windows. Set `ASIO_SDK_ROOT` to
the folder of the Steinberg ASIO SDK, and `CXX` and `AR` to the C++ compiler and archiver for the target.

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).
