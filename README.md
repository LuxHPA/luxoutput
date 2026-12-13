# LuxOutput

The native audio output of [LuxHPA](https://luxhpa.github.io): a Rust library that lists the output
devices, reads what a device takes and opens it exactly at the rate and format of the stream, on
ALSA, CoreAudio, OSS, WASAPI, ASIO and Android. LuxPlayer and the LuxDroid app play through it.

To download, install and use LuxHPA, see [luxhpa.github.io](https://luxhpa.github.io).

[include/luxoutput.h](include/luxoutput.h) is the C interface of the library; `LuxHPA.Output` is the
.NET binding over it.

## Build

`luxplayer` and `luxdroid` reference the binding by relative path, so the repository is cloned
next to them. The build needs Rust with `cargo` and the .NET 10 SDK; on Linux also a C compiler and
the alsa-lib headers. The .NET build runs `cargo` itself.

```sh
git clone https://github.com/LuxHPA/luxoutput.git
dotnet build luxoutput/LuxOutput.slnx -c Release
cargo test --workspace --manifest-path luxoutput/Cargo.toml
```

The `asio` feature, or `-p:LuxOutputAsio=true` on the .NET build, adds ASIO on Windows; it needs
`ASIO_SDK_ROOT` naming the Steinberg ASIO SDK, and `CXX` and `AR` naming the C++ compiler and the
archiver of the target.

On Android the library carries the Opus decoder of LuxDroid: the build compiles libopus 1.6.1 from
the extracted sources of its release, which `OPUS_SOURCE_ROOT` names, with the compiler and the
archiver cargo-ndk sets for the target.

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).
