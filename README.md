# atmos67

오디오 비트스트림(IEC 61937)을 임의의 스피커 배치에 맞춘 스피커별 PCM으로 풀고, 룸 보정을 거쳐 AES67로 내보냅니다. 수신기는 AES67 모드의 Dante 스피커·앰프 등입니다. AES67 카드는 필요 없습니다. 보통 이더넷으로 송출합니다.

쓰는 방법은 두 가지입니다.

1. **OSMC(Vero V)의 Kodi와 함께 (주 대상, 패키지와 Kodi 애드온 제공).** Kodi가 비트스트림을 ALSA 루프백으로 패스스루하면, atmos67이 그것을 디코딩합니다. 그다음 보정(SECS 2R 엔진 내장), 볼륨 조절, AES67 송출(RTP·SAP·PTP)까지 직접 합니다. 아래 "OSMC (Vero V) 패키지"를 봅니다.
2. **HDMI 입력이 있는 보드에서 기존 도구와 함께.** `arecord`로 받은 HDMI 캡처를 디코딩만 하고, 그 뒤 보정은 CamillaDSP가, 송출은 aes67-linux-daemon이 맡습니다. 아래 "실행"을 봅니다. 처음 구상했던 구성이고, 보드에서는 시험하지 않았습니다.

```
arecord ─> atmos67 ─> CamillaDSP ─> RAVENNA ALSA 장치 ─> AES67 (RTP)
(HDMI)    (디코딩)    (보정 필터)    (aes67-linux-daemon)
```

**지원하는 장비.** 패키지(`.deb`)와 애드온은 Vero V의 OSMC(Debian bullseye armhf, Kodi 21) 전용입니다. `atmos67` 바이너리 자체는 ALSA 캡처 스트림만 받으면 되는 일반 Linux 프로그램입니다. 지금까지 aarch64 Alpine(musl)과 armv7 bullseye에서 시험했습니다. 다른 Linux 기반 Kodi에서도 같은 구성(`snd-aloop` → atmos67)이 가능해 보이지만 확인하지 않았습니다. 해 보려면 커널에 `snd-aloop` 모듈이 있어야 하고, 서비스와 애드온은 그 배포판에 맞춰 다시 만들어야 합니다. Windows, Android, macOS의 Kodi는 지원하지 않습니다. ALSA와 Linux 전용 기능을 쓰기 때문입니다.

## 지원 범위

| 포맷 | 상태 | 디코더 |
|---|---|---|
| E-AC-3 JOC (Dolby Digital Plus Atmos) | 객체 렌더 | [OpenJOC](https://github.com/chyinan/OpenJOC)(Vero V용으로 빠르게 고친 판, [`vendor/`](vendor/README.md)) |
| E-AC-3 (Atmos 아님), OpenJOC가 거부한 Atmos 스트림 | 채널 베드 | FFmpeg |
| AC-3 | 채널 베드 | FFmpeg |
| TrueHD Atmos | 객체 렌더 | [truehd](https://github.com/truehdd/truehdd) + 자체 렌더러 |
| TrueHD | 채널 베드 | truehd |
| DTS, DTS-HD High Resolution, DTS-HD Master Audio | 채널 베드 | [dca](https://github.com/harletty/harletty-bridge) / FFmpeg |
| DTS:X | 표준 프레젠테이션 7.1.4(무손실 MA 및 손실 HRA 캐리어)와 대체 프레젠테이션의 동적 객체(IMAX Enhanced 등 `7.1.4+1~5`, `5.1+1`, 실험적)를 디코딩해 임의 배치로 렌더합니다(2026-12-07). 표준 7.1.4는 샘플로 확인했고, 대체 객체 프레젠테이션은 단위 시험으로만 확인했으며 실제 영화·실기에서는 확인하지 않았습니다. | [dca](https://github.com/harletty/harletty-bridge) + 자체 렌더러 |
| 스테레오·멀티채널 LPCM (2~8채널, Kodi가 직접 디코딩하는 FLAC·Opus·AAC·LPCM과 메뉴 효과음) | 채널 베드로 렌더하고 보정과 베이스 매니지먼트를 함께 적용합니다. 16비트·32비트·float, 48 kHz가 아니면 48 kHz로 바꿉니다. 스테레오에 `--upmix`를 주면 7.1로 업믹스해 배치 전체로 펼칩니다(아래 "스테레오 업믹스"). 멀티채널 순서는 `--pcm-order`(`alsa` 기본, `smpte`, `cea`)로 고릅니다(2026-12-07, 단위·합성 E2E 시험으로만 확인했고 실기 Kodi 루프백 채널 순서는 아직 확인하지 않았습니다). | FFmpeg (libswresample, libavfilter `surround`) |
| MAT 2.0 PCM (Apple TV 등의 Atmos) | 미지원. 무음을 냅니다. | |
| 48 kHz가 아닌 비트스트림 | 미지원. 무음을 냅니다. | |

**DTS:X 디코딩.** `harletty-bridge`의 네이티브 Rust `dca` 크레이트(LGPL-2.1-or-later)로 DTS-HD MA·HRA의 DTS:X 확장을 직접 디코딩하므로 별도 FFmpeg 패치가 필요하지 않습니다. 표준 프레젠테이션의 천장 4채널(TFL, TFR, TBL, TBR)과 대체 프레젠테이션(IMAX 등)의 동적 객체 파형을 꺼내고 베드에 섞여 있던 폴드(fold) 성분을 뺀 뒤 `atmos67`의 베드·VBAP 객체 렌더러로 임의 스피커 배치에 보냅니다. 일반 DTS 코어와 DTS:X 확장이 없는 일반 손실 HRA는 FFmpeg로 폴백합니다. 대체 객체 프레젠테이션은 `dca` 크레이트에서도 실험적이며 실제 영화로는 확인하지 않았습니다(2026-12-07).

채널 베드는 채널마다 같은 이름의 스피커로, 없으면 표준 위치에서 5° 이내에 있는, 이름이 표준이 아닌 스피커로 보냅니다(표준 이름의 스피커는 제 채널을 내므로, 그 근처의 채널은 아래처럼 접습니다. 2026-12-07). 그것도 없으면 센터와 서라운드는 표준 다운믹스(ITU-R BS.775, Dolby Lo/Ro와 7.1→5.1) 계수로 접습니다(2026-11-25). 센터는 FL, FR에 −3 dB씩, 사이드나 백 서라운드는 같은 쪽의 다른 서라운드로, 그것도 없으면 같은 쪽 앞 스피커로 갑니다. 그 스피커에 베드의 다른 채널이 이미 가면 −3 dB로 합치고, 아니면 레벨 그대로 옮깁니다(예: 5.1(back) 베드의 BL, BR을 사이드 스피커로). 이름이 표준이 아닌 스피커(사용자 배치)가 접을 스피커보다 그 채널 위치에 가까우면 그 채널은 패닝합니다. 표준 이름의 높이나 와이드 스피커가 더 가까운 것은 따지지 않습니다(2026-12-07). 높이와 와이드 채널은 주변 스피커로 패닝(VBAP)합니다. 7.1.4의 Lb·Rb·TBL·TBR처럼 네 스피커 이상이 한 평면에 있으면 그 면을 나누는 두 가지 삼각형의 게인을 평균해, 좌우가 대칭이고 게인이 튀지 않게 합니다(2026-12-07, 단위 시험으로만 확인). 배치 파일의 좌표는 f32라 한 평면에 정확히 놓이지 않으므로 평면 판정에 여유를 둡니다. 프리셋의 Ls·Rs는 Lb·Rb가 없는 배치(5.1, 5.1.2, 5.1.4)에서는 ±90°가 아니라 ±110°에 둡니다. ±90°면 뒤쪽을 덮는 삼각형이 없어 정후방의 소리가 한쪽 서라운드로만 갔습니다. 어느 삼각형에도 들지 않는 소리(스테레오의 뒤쪽 등)는 가장 가까운 스피커로 가고, 같은 거리면 똑같이 나눕니다(2026-12-07, 단위 시험으로만 확인). 계수는 단위 시험으로만 확인했고 실기에서 들어 보지 않았습니다. LFE는 `lfe` 역할 스피커로만 가고(여럿이면 N대가 1/N씩 나눠 합이 하나와 같습니다), 없으면 버립니다.

### 스테레오 업믹스

`--upmix`(Kodi 애드온의 "스테레오 업믹스")를 주면 Kodi가 직접 재생하는 스테레오 PCM을 FFmpeg의 `surround` 필터로 7.1로 펼친 뒤, 위의 채널 베드와 같은 방법으로 배치에 맞춥니다(2026-12-07). 필터는 FreeSurround 계열의 STFT 업믹서입니다. 주파수 빈마다 두 채널의 레벨과 위상 차이로 위치를 정하므로, 가운데에 있는 소리(대사, 보컬)는 센터 스피커가 함께 내고, 두 채널이 공유하지 않는 소리(잔향, 앰비언스)는 서라운드로 갑니다. 직접 구현하지 않고 이 필터를 쓴 까닭은, 비교한 오픈소스 업믹서 가운데 실시간으로 돌면서 대사를 서라운드로 흘리지 않는 것이 이것과 FreeSurround 계열뿐이었고, atmos67이 이미 FFmpeg를 링크하기 때문입니다.

- 필터의 LFE 출력은 끕니다(`lfe=0`). 저역은 메인 채널에 남고, 서브우퍼로는 베이스 매니지먼트가 보냅니다.
- 분석 창은 2048 샘플이고 출력이 21.3 ms(1024 샘플) 늦어집니다. 필터 기본값(4096)이면 출력이 한때 4096 프레임 가까이 밀려, 디코더가 캡처 클록을 따라가려고 무음을 끼워 넣는 기준(3072 프레임)을 넘습니다.
- PCM이 끝나고 비트스트림이 시작되면 필터가 쥐고 있던 소리를 무음으로 밀어 내보낸 뒤 비트스트림을 냅니다. 그래서 출력 프레임 수와 비트스트림의 시작 위치는 업믹스를 켜지 않았을 때와 같습니다.
- 스피커가 둘뿐인 배치에서는 업믹스하지 않습니다.
- 2026-12-07에 확인한 것: 가운데 소리는 FL·FR·FC에, 한쪽 끝은 그쪽 앞 스피커에만, 서로 무관한 두 채널은 서라운드까지 고르게, 역위상은 뒤쪽으로 갔습니다(FFmpeg 9.1의 필터 단독 측정과 단위·E2E 시험). 실기에서 들어 보지 않았고, 센터로 모으는 정도(`flx`/`frx`)는 필터 기본값입니다. 필터 처리량은 M1 VM의 한 코어에서 실시간의 약 90배(7.1 출력)였고 Vero V에서는 재지 않았습니다.
- 2.0 AC-3처럼 비트스트림으로 오는 스테레오는 업믹스하지 않습니다.

실제 HDMI 입력과 AES67 송출은 실기에서 확인하지 않았습니다. 아래 "시험"의 결과는 모두 파일을 FFmpeg로 IEC 61937에 담아 넣은 것입니다.

## 빌드

Rust 1.100(`rust-toolchain.toml`로 고정)와 FFmpeg 개발 라이브러리, clang이 필요합니다.

```sh
apk add ffmpeg-dev clang-dev pkgconf musl-dev   # Alpine (FFmpeg 8.0, 8.1.3에서 확인)

cargo build --release
cargo test
cargo test --release -- --ignored    # samples/ 의 실제 파일로 하는 시험 (ffmpeg 명령 필요)
```

- musl(Alpine)에서는 `RUSTFLAGS="-C target-feature=-crt-static"`이 필요합니다.
- 예전에는 rustc가 `truehd` 크레이트를 최적화하는 데 메모리가 10 GB 넘게 들어 그 크레이트만 최적화 없이 빌드했습니다. rustc 1.100에서는 aarch64·armv7 모두 전체 빌드의 rustc 최대 메모리가 약 1.3 GB여서 지금은 모두 최적화합니다(2026-11-25).

## 스피커 배치

`--layout 7.1.4` 같은 프리셋(`2.0`, `5.1`, `5.1.2`, `5.1.4`, `7.1`, `7.1.2`, `7.1.4`, `7.1.6`, `9.1`, `9.1.2`, `9.1.4`, `9.1.6`, `22.2`)이나 `--layout-file`로 임의 배치를 줍니다. `22.2`는 명령줄 렌더링만 지원하며 SECS·수동 보정과 Kodi 애드온에서는 제외됩니다. 파일은 OpenJOC 형식이고 예시는 [`tests/fixtures/layout-5.1.2.json`](tests/fixtures/layout-5.1.2.json)에 있습니다.

- **방위각은 왼쪽이 양수입니다.** 정면이 0, 왼쪽 30°에 있는 스피커는 `30`, 오른쪽은 `-30`입니다. 고도는 위가 양수입니다.
- 출력 채널 순서는 파일에 적은 순서이며, 실행하면 stderr에 표시됩니다.

## 실행

HDMI 입력이 있는 보드에서 aes67-linux-daemon과 함께 쓰는 방법입니다. Kodi가 설치된 OSMC(Vero V)에서는 아래 "OSMC (Vero V) 패키지"를 봅니다.

### 1. AES67 스트림 구성

[aes67-linux-daemon](https://github.com/bondagit/aes67-linux-daemon)을 설치한 뒤, 배치에 맞는 스트림 구성을 만들어 데몬의 `status_file`로 씁니다. 8채널씩 48 kHz L24 스트림으로 나뉩니다.

```sh
atmos67 --layout-file layout.json --aes67-sources > status.json
```

### 2. 캡처 형식

HDMI는 포맷에 따라 다른 형식으로 비트스트림을 싣습니다. `atmos67`은 캡처 형식을 스스로 알 수 없으므로 `arecord`에 준 것과 같은 값을 알려 줘야 합니다.

| 소스가 보내는 포맷 | 캡처 | `atmos67` 옵션 |
|---|---|---|
| TrueHD, DTS-HD (HBR 모드) | 8채널 192 kHz | `--input-channels 8` |
| E-AC-3 | 2채널 192 kHz | (기본값) |
| AC-3, DTS | 2채널 48 kHz | `--input-rate 48000` |
| 멀티채널 LPCM (2~8채널) | 2~8채널, 16/32비트·float | `--input-channels 2..8`, `--input-format S16_LE\|S32_LE\|FLOAT_LE`, `--pcm-order alsa\|smpte\|cea` |

8채널 192 kHz 캡처는 8채널 전체에 실린 스트림과 앞 2채널에만 실린 스트림을 모두 찾으므로, 캡처 장치가 형식을 고정해 줄 수 있다면 이 한 가지로 E-AC-3까지 받을 수 있습니다. 소스가 HDMI 전송 속도를 바꾸는 포맷(AC-3, DTS)은 캡처를 다시 시작해야 합니다. 3~7채널이나 비-16비트(`S32_LE`, `FLOAT_LE`) 캡처는 처음부터 PCM으로 처리합니다.

### 3. 보정 없이 재생

`hw:HDMIIN`과 채널 수 `8`은 장치와 배치에 맞게 바꿉니다.

```sh
arecord -D hw:HDMIIN -f S16_LE -c 8 -r 192000 -t raw \
  | atmos67 --layout-file layout.json --input-channels 8 \
  | aplay -D plughw:RAVENNA -f FLOAT_LE -c 8 -r 48000 -t raw
```

이 방식은 HDMI 소스 클록과 AES67의 PTP 클록 차이를 보정하지 않아 오래 틀면 끊깁니다. 상시 사용은 아래 CamillaDSP 경로를 씁니다.

### 4. 룸 보정

[SECS 2R](https://github.com/115dkk/Sound-Equalization-and-Correction-System-2R)의 `secs2r-cli`로 측정하고 필터를 설계합니다. 측정 스윕은 RAVENNA ALSA 장치로 재생하면 같은 AES67 경로로 스피커에 나갑니다. 이 절의 명령은 CLI 인자 정의를 보고 적은 것이고 실행해 확인하지는 않았습니다.

```sh
secs2r-cli project new room.secs --preset 5.1
secs2r-cli measure room.secs --position 1 --method native
secs2r-cli calibrate room.secs
secs2r-cli export room.secs --kind camilla-dsp --out export/
```

SECS 2R이 내보낸 CamillaDSP 설정은 장치가 파일 자리표시자로 돼 있습니다. `devices` 아래의 `capture`, `playback`을 다음으로 바꾸고 클록 보정 항목을 더합니다(CamillaDSP v4 문법).

```yaml
devices:
  samplerate: 48000
  enable_rate_adjust: true
  resampler:
    type: AsyncSinc
    profile: Balanced
  capture:
    type: Stdin
    channels: 8
    format: F32_LE
  playback:
    type: Alsa
    channels: 8
    device: "hw:RAVENNA"
    format: S32_LE
```

```sh
arecord -D hw:HDMIIN -f S16_LE -c 8 -r 192000 -t raw \
  | atmos67 --layout-file layout.json --input-channels 8 \
  | camilladsp <내보낸 설정.yml>
```

설정 파일은 `export/` 아래에 디자인 이름으로 만들어집니다. SECS 2R의 프리셋·채널 배정이 `atmos67`의 출력 채널 순서와 맞는지 확인해야 합니다.

## OSMC (Vero V) 패키지

Kodi가 재생하는 영상의 오디오를 같은 장비에서 디코딩해 AES67로 보내는 구성입니다. Vero V에는 HDMI 입력이 없으므로 Kodi가 비트스트림을 ALSA 장치 `hdmi_atmos67`로 패스스루하고, 그 장치가 받은 데이터를 그대로 디코더에 넘깁니다.

```
Kodi ─> hdmi_atmos67 ─> atmos67-decode ─> atmos67 ─> FIFO ─> atmos67 --aes67-send ─> AES67 (RTP)
(패스스루) (ALSA file 플러그인,   (Kodi가 띄움)  (디코딩)          (송출)                    ptp4l (PTP)
           클록은 snd-aloop 재생 쪽)
```

`hdmi_atmos67`은 ALSA `file` 플러그인입니다. Kodi가 장치를 열 때마다 alsa-lib가 Kodi가 고른 채널 수·레이트·형식을 인자로 `atmos67-decode`를 띄우고, Kodi가 쓴 데이터를 바이트 그대로 넘깁니다. 재생 속도는 아무도 캡처하지 않는 `snd-aloop`의 재생 쪽이 정합니다. 디코더는 osmc 사용자로 돌고, 서비스가 연 FIFO에 하나씩 차례로(`flock`) 씁니다. 처음에는 루프백을 `arecord`로 캡처했지만 실기에서 두 가지 문제가 드러나 바꿨습니다(2026-12-11).

- alsa-lib(1.2.4)는 카드에 속하지 않은 `type hw` 장치를 장치 목록에서 빼므로 Kodi가 `atmos67 (AES67)`을 보여 주지 않았습니다.
- Vero V 커널(4.9)의 `snd-aloop`은 캡처가 열려 있는 동안 재생 쪽을 캡처의 형식으로만 열게 합니다(`pcm_notify=1`이어도). Kodi는 PCM에서 패스스루로 바꿀 때 닫자마자 1 ms 안에 새 형식으로 다시 여는데, 캡처가 그보다 늦게 따라가므로 열기에 실패하고 Kodi가 다른 장치로 넘어갔습니다.

`file` 플러그인은 ALSA 버퍼 하나만큼을 쥐고 있다가 넘기므로, 디코더가 받는 시점은 루프백이 그 샘플을 "재생한" 시점과 거의 같습니다(아래 "영상과의 동기"의 실측).

Vero V의 커널은 서명된 모듈만 받기 때문에(`CONFIG_MODULE_SIG_FORCE`) aes67-linux-daemon의 RAVENNA 커널 모듈을 올릴 수 없습니다. 그래서 송출은 `atmos67 --aes67-send`가 직접 합니다. 8채널씩 48 kHz L24, 1 ms 패킷의 멀티캐스트 RTP 스트림을 보내고 SAP로 알리며, 재생하지 않는 동안에는 무음을 보냅니다. RTP 타임스탬프는 시스템 클록에서 읽은 PTP 시간이고, 시스템 클록은 linuxptp(`ptp4l`, 하드웨어 타임스탬프가 있으면 `phc2sys`도)가 PTP에 맞춥니다.

### 빌드

패키지(`.deb`)와 Kodi 애드온은 Kodi 애드온 모노레포 `kodi-extras`에 있습니다(2026-11-25에 이 저장소에서 옮겼습니다). 애드온은 `addons/service.atmos67/`, 패키징(deb 트리, Dockerfile, 빌드 스크립트)은 `packages/atmos67/`에 있습니다. 패키지는 이 저장소의 커밋 하나(`packages/atmos67/atmos67-source`의 `ATMOS67_REV`)를 꺼내 빌드하므로, 여기서 고친 것을 패키지에 넣으려면 커밋한 뒤 그 값을 바꿉니다.

Docker가 있는 Linux(arm64 또는 amd64)에서 OSMC의 userland(Debian bullseye, armhf)용으로 교차 빌드합니다. FFmpeg는 필요한 디코더(AC-3, E-AC-3, DTS 코어·HRA 폴백)와 PCM 리샘플(`libswresample`), 스테레오 업믹스(`libavfilter` `surround`)만 넣어 정적으로 링크합니다(DTS-HD MA와 DTS:X는 네이티브 Rust `dca` 크레이트가 디코딩합니다). `kodi-extras`에서:

```sh
docker build -t atmos67-armhf packages/atmos67
docker run --rm -v "$PWD":/work -v ~/Projects/atmos67:/atmos67:ro -w /work atmos67-armhf packages/atmos67/build.sh
```

시험이 armhf 바이너리를 실행하므로 커널에 32비트 ARM용 qemu가 등록돼 있어야 합니다(Docker Desktop은 돼 있고, 아니면 `docker run --privileged --rm tonistiigi/binfmt --install arm`).

`packages/atmos67/out/`에 `atmos67_<버전>_armhf.deb`와 `service.atmos67-<버전>.zip`이 생깁니다.

### 설치

```sh
sudo apt install ./atmos67_0.1.0_armhf.deb     # Vero V에서. alsa-utils, linuxptp, ethtool을 함께 설치합니다.
```

OSMC는 sudo의 `secure_path`를 끄므로 `sudo dpkg -i`는 `ldconfig`·`start-stop-daemon`을 찾지 못해 실패합니다. `apt`로 설치하거나 `sudo env PATH=/usr/sbin:/usr/bin:/sbin:/bin dpkg -i …`를 씁니다(2026-12-11 실기).

패키지는 `snd-aloop` 모듈을 올리고 서비스 세 개를 켭니다: `atmos67`(송출. 디코더는 Kodi가 장치를 열 때 뜹니다), `atmos67-ptp4l`, `atmos67-phc2sys`(하드웨어 타임스탬프가 없으면 건너뜁니다). 그 다음 Kodi에서:

1. 설정 → 애드온 → zip 파일에서 설치로 `service.atmos67-0.1.0.zip`을 설치합니다.
2. 애드온 설정에서 스피커 배치 프리셋, 네트워크 인터페이스, 멀티캐스트 주소, PTP 도메인을 고릅니다. 바꾸면 서비스가 다시 시작됩니다. 실제 위치와 거리는 측정 보정이 맞추므로 배치 파일은 애드온에서 고르지 않습니다(설정 파일의 `LAYOUT_FILE`로는 쓸 수 있습니다).
   - "스트림 구성"에서 어느 스피커를 어느 스트림(이름, 멀티캐스트 주소, 최대 8채널)에 넣을지 정합니다. 수신기마다 필요한 채널만 받게 할 수 있고, 스트림 이름이 수신기(예: Dante Controller)에 보이는 이름입니다. 정하지 않으면 순서대로 8채널씩 보냅니다. 고르는 목록은 지금 보정 모드에서 실제로 보내는 채널입니다. "끔"이면 렌더한 스피커(LFE 포함), 그 밖에는 보정 설계의 출력(메인과 `SW1`…)입니다. 모드를 바꾸면 없는 채널 이름은 송출기가 알리고 건너뜁니다.
   - "상태 보기"는 서비스, 보정 모드, PTP 그랜드마스터, 재생 여부, 볼륨, 지연, 송출 오류, 스트림 구성을 보여 줍니다.
   - "Dante 수신기 연결"은 네트워크의 Dante 장비를 찾아 AES67 모드를 켜거나 끄고(장비 재부팅 후 적용), 스트림을 수신기의 N번 채널부터 차례로 구독시킵니다. Dante Controller에서 하는 일과 같으며, 명령줄로는 `atmos67 dante list | aes67 | connect`입니다. Dante의 제어 프로토콜은 비공개라 [netaudio](https://github.com/chris-ritsen/network-audio-controller)의 역분석 구현(`netaudio-core`, Unlicense)을 씁니다. **Dante 장비에서는 아직 시험하지 못했습니다.** 동작하지 않으면 Dante Controller로 같은 이름의 스트림을 구독하면 됩니다. Dante 장비는 구독을 저장해 두므로 한 번이면 됩니다. 다만 스트림 구성을 바꾸거나 Vero의 IP 주소가 바뀌면 다시 구독해야 합니다. AES67 모드를 바꾼 뒤에는 설정을 다시 읽어 확인하는데, 장비가 설정을 알려 주지 않으면 실패 대신 `"confirmed": false`를 냅니다(명령은 보냈습니다).
3. 애드온 설정의 "Kodi 오디오 출력을 atmos67로 설정"을 실행합니다. 오디오 출력과 패스스루 장치를 `atmos67 (AES67)`로 바꾸고, 스피커 수를 7.1로, 모든 포맷의 패스스루를 켭니다. 7.1이면 Kodi가 직접 디코딩하는 멀티채널(AAC, FLAC 등)이 멀티채널 PCM으로 그대로 옵니다(2026-12-11 실기 확인, 아래 "Kodi가 직접 재생하는 소리"). Kodi를 다시 시작해야 장치가 목록에 나타날 수 있습니다.

애드온 없이 쓰려면 `/etc/atmos67/atmos67.conf`를 고치고 `sudo systemctl restart atmos67`을 합니다.

### 끄기와 제거

AES67 수신기 없이 잠시 쓰지 않을 때는 Kodi의 오디오 출력을 원래 장치(HDMI 등)로 돌리고 서비스를 끕니다. 송출기는 재생하지 않는 동안에도 무음을 멀티캐스트합니다.

```sh
sudo systemctl disable --now atmos67 atmos67-ptp4l atmos67-phc2sys     # 다시 쓸 때는 enable --now
```

꺼 둔 서비스는 패키지를 다시 설치하거나 업그레이드해도 꺼진 채로 남습니다(`deb-systemd-helper`). 다만 애드온 설정을 바꾸면 애드온이 서비스를 다시 시작하므로 그때 켜집니다(부팅 때 자동 시작은 여전히 꺼져 있음).

패키지를 지울 때도 먼저 Kodi의 오디오 출력을 다른 장치로 바꿉니다.

- `sudo apt remove atmos67`은 서비스를 멈추고 바이너리, 서비스 파일, ALSA 장치 `hdmi_atmos67`을 지웁니다. 설정(`/etc/atmos67/`, `snd-aloop`을 올리는 `/etc/modules-load.d/atmos67.conf`와 옵션)은 남아서, 다시 설치하면 그 설정과 서비스를 켜 두었는지를 이어서 씁니다. `sudo apt purge atmos67`은 이것까지 지웁니다. 이미 올라간 `snd-aloop`은 재부팅할 때까지 남습니다.
- Kodi는 시작할 때 읽은 ALSA 장치를 기억하므로, 제거한 뒤 Kodi를 다시 시작하기 전까지는 `atmos67 (AES67)`을 계속 엽니다. 그 장치가 골라져 있으면 소리 없이 `snd_pcm_writei` 입출력 오류만 납니다. 다시 시작하면 장치를 찾지 못하고 기본 장치로 재생합니다.
- 애드온은 Kodi에서 따로 제거합니다.

Vero V에서 설치, 제거, 다시 설치, purge, 새로 설치, 서비스를 끈 뒤 다시 설치를 차례로 해 보고 위와 같이 동작하는 것을 확인했습니다(2026-12-11, `kodi-extras`의 `atmos67-install-remove` 브랜치 패키지). 그 전 패키지는 제거한 뒤에도 ALSA 설정이 conffile로 남아 장치가 계속 정의돼 있었고(`aplay -L`에 보임) Kodi가 그 장치로 재생하면 입출력 오류만 났으며, 다시 설치하면 꺼 둔 서비스도 다시 켰습니다.

### 64비트 바이너리 (시험용)

Vero V는 userland가 32비트(armhf)지만 커널은 arm64입니다. 그래서 userland에 기대는 것이 없는 완전 정적 aarch64 바이너리를 패키지의 `/usr/bin/atmos67` 대신 쓸 수 있습니다. 실기에서 돌지만 빠르지 않았습니다(2026-12-11, 2026-12-07에 만든 바이너리로 60초 입력: E-AC-3 JOC 5.1.2 110초, TrueHD Atmos 31.7초, TrueHD 7.1 20.7초. 32비트 패키지는 91초, 32.6초, 17.0초). arm64 Linux에서 `kodi-extras`로 다음처럼 만듭니다.

```sh
docker build -t atmos67-aarch64 -f packages/atmos67/Dockerfile.aarch64 packages/atmos67
docker run --rm -v "$PWD":/work -v ~/Projects/atmos67:/atmos67:ro -w /work atmos67-aarch64 packages/atmos67/build-aarch64.sh
```

결과는 `packages/atmos67/out/atmos67-<버전>-aarch64`입니다. musl로 정적 링크하고, FFmpeg는 armhf 패키지와 같은 구성입니다.

- **확인한 것** (M1 VM): 시험(단위, `tests/e2e.rs`, `tests/send.rs`, `tests/samples.rs`)이 통과합니다. armhf Debian bullseye 컨테이너(arm64 커널)에서도 돕니다. 출력은 같은 머신의 동적 빌드와 바이트 단위로 같고, 속도도 같습니다. 32비트 바이너리와는 출력이 조금 다릅니다. 부동소수점 계산 경로가 다르기 때문입니다.
- **Vero V에서 비교하기**: 60초 입력 두 개를 FFmpeg로 만들어(아래, "시험"의 샘플 파일) 바이너리와 함께 Vero V로 옮긴 뒤 비교합니다.

  ```sh
  ffmpeg -ss 120 -t 60 -i "samples/Audio Test Files/Dolby Atmos TrueHD, E-AC-3 7.1.4.mkv" -map 0:a:0 -c copy -f spdif truehd-atmos-60s.spdif
  ffmpeg -t 60 -i "samples/Audio Test Files/Dolby Atmos E-AC-3 5.1.2.mp4" -map 0:a:0 -c copy -f spdif eac3-joc-60s.spdif
  ```

  Vero V에서:

  ```sh
  for b in /usr/bin/atmos67 ./atmos67-0.1.0-aarch64; do
      time $b --layout 7.1.4 --input-channels 8 < truehd-atmos-60s.spdif > /dev/null
      time $b --layout 7.1.4 < eac3-joc-60s.spdif > /dev/null
  done
  ```

  `real`이 60초보다 충분히 작아야 실시간으로 돕니다.
- **바꿔 쓰기**: `sudo install -m 755 atmos67-0.1.0-aarch64 /usr/bin/atmos67 && sudo systemctl restart atmos67`. 되돌리려면 `.deb`를 다시 설치합니다. 패키지를 업그레이드해도 32비트로 돌아갑니다.

### 보정, 베이스 매니지먼트, 볼륨

송출기가 보내기 전에 스피커를 보정합니다. 애드온의 "베이스 매니지먼트·레벨" 범주에서 모드를 고릅니다.

| 모드 | 하는 일 |
|---|---|
| 끔 | 렌더한 스피커를 그대로 보냅니다(LFE 채널 포함). |
| 수동 | 스피커 그룹(프런트, 센터, 서라운드, 백, 천장)마다 크로스오버(Linkwitz–Riley 12/24 dB)를 걸어 저역과 LFE(+10 dB)를 서브우퍼로 보내고, 스피커별 레벨과 거리를 적용합니다. 서브우퍼가 여럿이면 똑같이 나눠 냅니다. |
| 측정 보정 | 보정 마법사로 측정해 [SECS 2R](https://github.com/115dkk/Sound-Equalization-and-Correction-System-2R)이 설계한 보정(EQ, FIR, 레벨, 지연, 크로스오버, 서브우퍼 정렬)에 스피커별 레벨(명령줄 `--write-design --base`에서는 지연도 함께)을 더해 적용합니다. |

- 보정이 켜져 있으면 서브우퍼가 출력 채널 끝에 붙습니다(7.1.4와 서브 2대면 메인 11 + 서브 2 = 13채널, 스트림 8 + 5). 보정은 1024프레임 블록으로 처리해 약 21 ms의 지연이 더해지고, 합산이 클리핑되지 않도록 10 dB 낮게 나갑니다.
- **보정 마법사**("룸 보정" 범주): USB 측정 마이크(ALSA 장치, 예 `plughw:1,0`), 마이크 보정 파일, 측정 위치 수를 정하고 "보정 시작"을 누릅니다. 서비스를 측정 모드로 다시 시작한 뒤 위치마다 모든 스피커에서 스윕을 재생하고, 끝나면 SECS 2R로 보정을 설계해 측정 보정 모드로 바꿉니다. 설계는 몇 분 걸립니다. 같은 일을 명령으로도 할 수 있습니다.

  ```sh
  atmos67 calibrate start --layout 7.1.4 --subs 2 --project DIR --control /run/atmos67/control --mic plughw:1,0
  atmos67 calibrate measure --project DIR --control /run/atmos67/control --mic plughw:1,0 --position 1
  atmos67 calibrate finish --project DIR --control /run/atmos67/control --mic plughw:1,0 --out DESIGN_DIR
  ```

- **볼륨**: 패스스루 중에는 Kodi가 소리를 줄이지 않으므로, 애드온이 Kodi의 볼륨 변경을 송출기에 보냅니다. 100 %가 "최대 볼륨"이고 그 아래 60 dB를 씁니다. 바뀐 볼륨은 설정 파일에도 적어 두므로, 서비스가 스스로 다시 시작해도(그랜드마스터 변경 등) 그 볼륨으로 켜집니다. Kodi가 직접 재생하는 PCM(스테레오·멀티채널 LPCM)은 Kodi가 이미 볼륨을 적용했으므로, 송출기는 그 구간에 볼륨과 음소거를 다시 걸지 않습니다. 디코더가 출력 끝에 PCM 프레임을 표시하는 채널을 하나 더 붙이고(`--pcm-channel`), 송출기가 같은 플래그로 그 채널을 읽어 떼어 냅니다. 바뀌는 지점은 프레임 단위로 정확합니다.
- **레벨·거리가 지금 설계에 없는 출력이면** (서브 수나 배치를 바꾼 뒤 남은 `SW2`, `Lb` 등) 그 항목만 알리고 빼며, 나머지 보정은 그대로 적용합니다.
- **측정이 끊기면 다시 잽니다.** 측정 신호를 보내는 동안 송출기가 100 ms 넘게 밀리면 신호에 빈틈이 생기므로, 송출기가 그 측정을 거부하고(`the sender fell behind the clock while playing; play again`) 보정 단계가 실패합니다. 그 위치를 다시 측정합니다.
- 명령줄에서는 디코더의 `--input-format`·`--pcm-order`(멀티채널 LPCM 채널 순서)·`--upmix`(스테레오 PCM 업믹스, 위 "스테레오 업믹스"), `--write-design`(수동 설계 만들기), 송출기의 `--dsp`·`--streams`·`--volume`·`--control`, 디코더와 송출기 사이에 PCM 표시 채널을 두는 `--pcm-channel`(두 쪽에 함께 줍니다), 보정만 돌리는 `--dsp-only`가 있습니다(`atmos67`을 인자 없이 실행하면 전체 사용법이 나옵니다).

### 알아 둘 것

- **Kodi가 직접 재생하는 소리.** 스테레오 음악과 메뉴 효과음처럼 Kodi가 패스스루하지 않고 2채널 PCM으로 내는 소리는 앞 스피커 두 개(FL, FR)로 나가고, 보정(측정 보정, 베이스 매니지먼트, 레벨)도 같이 받습니다. 그래서 2.0이나 2.1(`2.0` 배치에 서브 1대) 구성에서도 음악을 들을 수 있습니다. "스피커" 범주의 "스테레오 업믹스"를 켜면 이 소리를 배치 전체로 펼칩니다(위 "스테레오 업믹스"). 멀티채널은 Kodi가 FLOAT_LE 8채널, ALSA 순서(FL FR BL BR FC LFE SL SR)로 내고, 이것이 `--pcm-order`의 기본값 `alsa`와 같아 채널 베드로 맞는 스피커에 갑니다(2026-12-11 Vero V 실기, 채널마다 다른 주파수의 7.1 FLAC으로 확인). 비트스트림이 끝나고 PCM이 시작될 때는 마지막 버스트 페이로드 이후 처음 100 ms가 빠집니다(아래 "동작").
- **PTP 하드웨어 타임스탬프.** Vero V(이더넷 드라이버 `st_gmac`)는 지원하지 않습니다. `ethtool -T eth0`이 `software-*`만 보이고 `PTP Hardware Clock: none`이며 `/dev/ptp*`도 없습니다(2026-12-11 실기). 그래서 `atmos67-ptp4l`은 `ptp4l -S`로 시스템 클록을 직접 맞추고, `atmos67-phc2sys`는 조건 검사에서 건너뜁니다. 서비스는 시작할 때 이것을 보고 고르므로, 하드웨어 타임스탬프가 있는 인터페이스라면 `ptp4l -H`와 `phc2sys -a -rr`로 돕니다. 소프트웨어 타임스탬프의 정밀도는 보통 수십 µs이고, 수신기가 그 정밀도로 잠기는지는 수신기마다 확인해야 합니다.
- **PTP와 시스템 시각.** 기본 설정은 네트워크에서 가장 좋은 클록이 그랜드마스터가 됩니다. 다른 장비가 그랜드마스터가 되면 Vero V의 시스템 시각이 그 장비를 따라가므로, 그 장비가 실제 시각을 주지 않으면(Dante 장비 등) 시스템 시각이 틀어지고 NTP와도 충돌합니다. Vero V의 시각을 지키려면 `/etc/atmos67/ptp4l.conf`의 `priority1`을 낮춰 Vero V를 그랜드마스터로 만듭니다.
- **영상과의 동기.** Kodi는 루프백 뒤의 지연을 모르므로, 애드온이 영상이 시작될 때마다 Kodi의 오디오 오프셋을 정해 영상을 늦춥니다("영상 동기" 범주). 오프셋은 다음 값의 합입니다.
  - 송출기가 알려 주는 값: 송출 버퍼, 보정 블록(21 ms), SECS 설계의 필터 지연
  - 캡처와 디코딩 여유: 40 ms로 둔 추정값. Vero V에서 Kodi와 같은 ALSA 버퍼(200 ms, 주기 50 ms)로 무음 뒤 톤을 `hdmi_atmos67`에 재생하고, 루프백이 그 샘플을 재생했다고 하는 시각과 그 샘플이 실린 RTP 패킷의 PTP 시각을 비교하니 송출 버퍼(100 ms) 위로 PCM 약 +5, AC-3 −11, E-AC-3 +20~28, TrueHD +12~21, DTS +61~64 ms였습니다(2026-12-11, 포맷마다 3번, FFmpeg 인코더 지연 포함, 수신기 없이 송출 시각까지만). 평균은 약 +19 ms입니다
  - 업믹스 지연 21.3 ms: "스테레오 업믹스"가 켜져 있고, 재생 중인 오디오가 2채널 이하이며 패스스루 포맷(AC-3, E-AC-3, DTS 계열, TrueHD)이 아닐 때만(Kodi가 PCM으로 내는 경우)
  - 수신기 지연: 보정 마법사가 마이크로 잽니다(`atmos67 calibrate latency`). 송출기에서 청취 위치까지의 시간이라 수신기, 앰프, 공기 중 전파가 모두 들어갑니다
  - 미세 조정
- **라이선스.** atmos67은 GPL-3.0-only입니다(`LICENSE`). 바이너리에 FFmpeg(LGPL), `dca` 크레이트(LGPL-2.1-or-later, `LICENSES/dca-NOTICE.txt`), SECS 2R 크레이트(AGPL-3.0-only), SpatialAudioBridge에서 옮긴 코드(Apache-2.0, `LICENSES/SpatialAudioBridge-Apache-2.0.txt`), OpenJOC(Apache-2.0, 이 가운데 고친 크레이트 4개는 `vendor/`에 소스가 있음), `netaudio-core`(Unlicense)가 들어 있습니다. GPLv3 13조에 따라 함께 배포할 수 있지만, 배포할 때는 각 고지·조건도 따라야 하고 결합물 가운데 SECS 부분에는 AGPL이 적용됩니다.

### 확인한 것과 확인하지 못한 것

처음에는 Vero V 실기 없이 만들었고, 2026-12-11에 실기(OSMC May 2026, 커널 4.9.269-93-osmc, Kodi 21.3, `9ea1540` 빌드 패키지)에서 아래를 확인했습니다.

Vero V 실기에서 확인한 것 (2026-12-11):

- 패키지 설치, `snd-aloop` 적재(`pcm_notify=1`), 서비스 기동. PTP 하드웨어 타임스탬프는 없어 `ptp4l -S`로 돌고, 다른 PTP 장비가 없어 Vero V가 그랜드마스터가 됩니다.
- armhf 바이너리의 단위 시험 148개, `tests/e2e.rs` 22개, `tests/send.rs` 11개가 실기에서 통과합니다. `tests/send.rs`와 멀티캐스트 인터페이스 단위 시험은 qemu-user가 `IP_MULTICAST_IF`를 구현하지 않아(ENOPROTOOPT) 패키지 빌드에서는 빼고 실기에서 돌립니다.
- Kodi가 `atmos67 (AES67)`을 HDMI 장치로 보여 주고, AC-3·E-AC-3·DTS·DTS-HD MA·TrueHD 패스스루를 모두 이 장치로 엽니다(위 "OSMC (Vero V) 패키지"의 `file` 플러그인 구성으로 바꾼 뒤).
- 재생을 멈추지 않고 AC-3 → TrueHD 7.1 → 7.1 FLAC(PCM) → DTS-HD MA 7.1 → E-AC-3 7.1 → DTS:X 7.1.4 → AC-3로 바꿔 열어도 매번 디코더 하나가 새 형식으로 떠서 RTP가 이어지고(1초 1000패킷, 시퀀스 빈틈 0), Kodi가 다른 장치로 넘어가지 않습니다. DTS:X는 천장 채널까지 나옵니다. SAP의 SDP도 나옵니다(수신은 Vero V 자신에서 멀티캐스트 루프로 확인).
- Kodi의 멀티채널 PCM은 FLOAT_LE 8채널 48 kHz, ALSA 순서이고 `--pcm-order alsa`(기본값)로 8채널 모두 맞는 스피커에 갑니다. 스피커 수를 7.1로 두면 Dolby Digital 트랜스코딩 없이 PCM으로 옵니다.
- 볼륨: 패스스루 중에도 Kodi가 볼륨 변경을 알려 애드온이 송출기 볼륨을 바꿉니다(50 %에서 −30 dB). Kodi가 직접 재생하는 PCM에는 Kodi가 볼륨을 걸고(50 %에서 −30 dB, 20 %에서 −48 dB) 송출기는 다시 걸지 않으므로, PCM과 패스스루가 같은 크기입니다.
- 애드온의 "Kodi 오디오 출력을 atmos67로 설정"이 쓰는 설정 값은 JSON-RPC로 모두 받아들여지고, 영상 시작 때 애드온이 `Player.SetAudioDelay`로 오프셋을 겁니다(로그). 애드온의 대화상자 UI 자체는 눌러 보지 않았습니다.
- 한 시간 남짓 여러 포맷을 재생하는 동안 송출 루프가 100 ms 넘게 밀린 적(`the timeline was N ms off the clock`)은 없었습니다.
- 속도는 아래 "성능"의 "Vero V" 표.

확인한 것 (arm64 Linux 컨테이너에서, armhf 바이너리는 qemu로 실행):

- 기존 시험 전부와 송출 시험이 armhf 바이너리로 통과합니다. 송출 시험은 12채널 입력이 두 멀티캐스트 스트림으로 나가 입력과 샘플 단위로 같고, 타임스탬프가 시스템 클록의 PTP 시간이며, SAP 안내가 나오는지 봅니다.
- 바이너리는 glibc 2.30 이하의 심볼만 쓰고(bullseye는 2.31) libc 계열 외의 공유 라이브러리가 필요 없습니다.
- `.deb`가 bullseye에 설치되고, ALSA가 `hdmi_atmos67` 정의를 Kodi가 붙이는 인자와 함께 읽고, `ptp4l`이 설정으로 뜨고, 서비스 스크립트가 `ptp4l`에서 그랜드마스터를 읽어 초당 1000패킷의 스트림과 SDP를 내보냅니다.
- OSMC 저장소의 Vero V 커널 패키지(4.9.269-93)에 `snd-aloop` 모듈이 들어 있습니다.
- 보정 처리가 SECS 2R의 CamillaDSP 내보내기와 같습니다. 시험용 7.1.4 방의 37개 경로가 SECS의 Convolution 내보내기와 상대 오차 3e-6 이내로 일치합니다.
- 보정 측정의 전체 경로. 송출기의 RTP를 받아 스피커마다 지연과 게인을 준 가짜 방을 마이크로 썼을 때, SECS가 설계한 보정이 메인 11개의 도달 시간을 같은 샘플로, 레벨을 0.01 dB 이내로 맞춥니다.
- 서비스 스크립트가 수동 보정 설계를 만들어 송출기에 넘기고, 제어 소켓이 osmc 그룹에 열립니다.

확인하지 못한 것:

- 실제 AES67 수신기와의 호환과 소프트웨어 PTP로 잠기는지(수신기가 없었습니다).
- 측정 중 송출기 로그의 `measurement sent, at most N ms late`가 수신기의 재생 여유보다 큰지. 시험 VM(socktainer)에서는 104초짜리 측정 하나에서 패킷 약 10만 개 가운데 152개가 5 ms 넘게, 가장 늦은 것은 20~49 ms 늦었습니다(2026-12-07). 크면 그만큼 늦은 측정을 거부해야 합니다.
- USB 측정 마이크(Vero V 앞면의 USB 포트에 꽂습니다)가 Vero V에서 잡히는지, osmc 사용자가 녹음할 수 있는지.
- 스테레오 업믹스가 실제로 어떻게 들리는지(대사가 센터에 머무는지, 서라운드가 과하지 않은지), Vero V에서의 부하.
- 다중 네트워크 인터페이스가 있는 Vero V 실기에서 멀티캐스트 송출 인터페이스 고정(`IP_MULTICAST_IF`) 동작(2026-12-07).
- **측정 중 녹음 끊김.** `arecord`가 오버런을 알리면 그 측정은 실패로 처리하고 다시 재게 합니다. 녹음이 빠진 채로 쓰면 뒤쪽 스피커가 앞당겨져 보정이 틀어지기 때문입니다. 실기에서 오버런이 자주 나는지는 아직 모릅니다.
- **측정 중 클록 차이.** 마이크(USB)와 송출(PTP)은 다른 클록입니다. 한 위치의 측정이 길어지면 뒤쪽 스피커의 지연이 그 차이만큼 틀어집니다(20 ppm에 60초면 약 1.2 ms). 또 마이크 경로의 지연이 커지면(시험에서 1초 넘게 늦었을 때) SECS가 측정을 잘못 해석합니다.
- **영상 동기.** Kodi의 오디오 오프셋 부호(음수가 영상을 늦추는지)와 `Player.SetAudioDelay`가 OSMC의 Kodi에서 듣는지. 마이크로 잰 지연에는 USB 마이크 자체의 지연(보통 몇 ms)이 더해집니다.
- 보정 처리의 실기 부하. M1에서는 실시간의 6~45배였습니다(아래 "보정 DSP"). 디코딩과 다른 프로세스라 다른 코어를 씁니다.

## 동작

- 손상된 버스트는 버리고 다음 버스트부터 다시 디코딩합니다.
- 디코딩된 오디오가 없는 구간(일시정지, 미지원 포맷)은 무음으로 채워 출력이 캡처 클록을 따라가게 합니다.
- 16비트 2·8채널 캡처에서는 IEC 61937 동기 워드가 최초 50 ms 넘게 없으면 PCM으로 보고 `--pcm-order`의 채널 베드로 냅니다. 다음 동기 워드가 나오면 그 앞까지가 PCM이고 거기서부터 비트스트림입니다. 비트스트림이 끝난 뒤에는 마지막 버스트 페이로드 이후 100 ms 동안 동기 워드가 없어야 PCM으로 전환하며, 그 100 ms 대기 구간은 내보내지 않고 그 전에 디코더가 쥐고 있던 소리를 먼저 냅니다. 3~7채널 캡처나 16비트가 아닌 캡처(`--input-format S32_LE|FLOAT_LE`)는 처음부터 PCM입니다(2026-12-07).
- E-AC-3는 버스트를 메인 프로그램(substream 0과 그 종속 프레임) 단위로 나눈 뒤 OpenJOC에 먼저 주고, 거부하면 그 버스트의 채널 베드를 냅니다. 네 번 연속 거부하면 약 1초에 한 번만 다시 시도합니다. OpenJOC가 2초 동안 실시간의 0.9배보다 오래 걸리면 그 스트림은 끝까지 베드로 냅니다(위 "성능 > Vero V").
- TrueHD 유닛 하나가 손상되면 디코더만 다음 동기 지점부터 다시 시작하고, 객체의 현재 위치·게인은 유지하되 예정돼 있던 이동만 비웁니다. E-AC-3에서 OpenJOC가 버스트를 거부해 베드로 넘어갈 때도 OpenJOC가 잡고 있던 앞 유닛의 출력은 냅니다.
- 송출기는 RTP·SAP 멀티캐스트 소켓의 송신 인터페이스를 경로가 가리키는 IPv4 주소에 고정합니다(`IP_MULTICAST_IF`, 2026-12-07). 입력(stdin)이 끝나면 쥐고 있던 것을 마저 보내고 SAP 삭제 알림을 보낸 뒤 끝납니다. 서비스를 멈추면 `atmos67-run`이 캡처를 멈춰 송출기의 입력을 끝내므로(systemd `KillMode=mixed`), 수신기 목록에 옛 스트림이 남지 않습니다.
- 송출기의 큐가 재생 중 1초 동안 버퍼보다 10 ms 넘게 많으면 초과분을 버립니다(`input ran N ms ahead; dropped it`). 실제 지연이 `latency`로 알리는 값을 넘지 않게 하려는 것이고, 그 순간 소리가 짧게 건너뜁니다.
- 송출 루프가 시계와 100 ms 넘게 어긋나면 타임라인을 시계로 다시 맞추고 `the timeline was N ms off the clock; restarted from it`를 남깁니다. 그때 측정 신호를 보내던 중이면 그 측정을 거부합니다. 그보다 짧게 밀린 것은 거부하지 않고, 측정 신호를 다 보낸 뒤 가장 늦게 나간 패킷이 몇 ms 늦었는지 남깁니다(`measurement sent, at most N ms late`, 2026-12-07). 수신기는 재생 시각이 지나 도착한 패킷을 버리므로, 수신기의 재생 여유보다 늦으면 측정 신호에 빈틈이 생깁니다.
- TrueHD Atmos의 객체는 OAMD의 위치와 게인을 따르고, 갱신 사이는 지정된 길이로 보간합니다. 새 메타데이터가 오면 같은 시각 이후로 잡혀 있던 옛 갱신은 버립니다.
- 객체의 패닝은 Dolby가 공개한 소비자 객체 렌더러 규격 [ETSI TS 103 448](https://www.etsi.org/deliver/etsi_TS/103400_103499/103448/01.01.01_60/ts_103448v010101p.pdf)(AC-4용이지만 TrueHD와 같은 메타데이터 모델)을 따릅니다(2026-12-07). 점 음원, 크기(size), 발산(divergence), 스냅, 구역 제한(zone), 높이 끄기, 트림(기본 트림 포함)을 반영합니다. 구현은 [SpatialAudioBridge](https://github.com/kristofferR/SpatialAudioBridge)의 것(Apache-2.0, `src/room.rs`)을 옮겼습니다. 화면 기준 위치(screen anchoring)는 화면 크기를 모르므로 위치를 바꾸지 않고 스냅만 끕니다. 거리(distance)와 `warp_mode`는 무시합니다. TrueHD Atmos 객체에만 쓰며, 채널 베드·E-AC-3 JOC(OpenJOC가 렌더)·DTS:X 동적 객체(구면 VBAP)에는 쓰지 않습니다.
  - 규격의 패너는 스피커마다 방 좌표의 목표점을 씁니다. 7.1.4·9.1.6 표 대신, 스피커의 방향에서 목표점을 계산합니다. 20° 넘게 높은 스피커는 천장(높이 45°면 벽에서 방의 1/4 안쪽, 90°면 한가운데), 나머지는 벽 위입니다. 앞 스피커의 30°가 방의 앞 모서리가 됩니다. 표준 방향의 스피커는 규격 표의 값과 같아집니다(Lw 0.2929, TFL (0.25, 0.25, 1) 등, 단위 시험). 앞뒤 위치가 0.1 안쪽으로 가까운 스피커는 한 줄로 묶어, 측정한 배치(앞 스피커 28°와 31° 같은)에서도 규격의 분리형 패너가 그대로 돕니다.
  - 그래서 방 안쪽 객체의 소리가 바뀌었습니다. 이전에는 방 한가운데의 객체를 모든 스피커가 똑같이 냈는데, 이제는 규격대로 사이드 한 쌍이 냅니다. 앞벽과 청취 위치의 중간이면 센터 −3 dB, 사이드 쌍 −6 dB씩입니다.
  - 갱신 블록의 시작 시점 단위 32샘플은 SpatialAudioBridge도 같은 값을 씁니다.
  - 단위 시험과 샘플 시험(12개 통과, 스피커 호명 파일의 결과는 이전과 같음)으로만 확인했고, 크기·스냅·구역이 실린 실제 콘텐츠로는 들어 보지 않았습니다.

## 시험

`cargo test`는 FFmpeg로 만든 합성 픽스처(채널마다 다른 주파수의 사인파)로 각 채널이 맞는 스피커로 가는지 봅니다. `cargo test --release -- --ignored`는 `samples/`의 공개 테스트 파일로 다음을 확인합니다.

| 샘플 | 결과 |
|---|---|
| AC-3 5.1, E-AC-3 5.1·7.1, TrueHD 7.1, DTS-HD MA 5.1·7.1, DTS-HD HRA 7.1 | 같은 배치로 렌더한 출력이 FFmpeg의 디코딩과 샘플 단위로 같고, 출력 길이가 캡처 길이와 같습니다. 기준 디코드는 컨테이너가 건너뛰라고 표시한 샘플도 남깁니다(`-flags2 +skip_manual`). IEC 61937에는 그 표시가 없어 atmos67은 그 샘플도 내기 때문입니다. FFmpeg 8.1은 `.dtshd` 헤더의 코덱 지연 1024 샘플을 그렇게 표시합니다. |
| DTS:X 7.1.4 | `dca` 크레이트로 표준 7.1.4 천장 4채널을 직접 디코딩하므로 패치 없는 FFmpeg 환경에서도 12채널(천장 4채널 포함)이 경고 없이 출력됩니다. 시스템 FFmpeg(`ffprobe`)가 높이를 디코딩하는 환경이면 12채널을 FFmpeg 출력과 비교합니다(2026-12-07, 패치 없는 FFmpeg 환경에서 통과). |
| Atmos test tones 1000Hz V4 (OpenJOC가 거부) | E-AC-3 코어의 5.1 베드가 FFmpeg의 디코딩과 같습니다. |
| TrueHD Atmos 7.1.4 (스피커를 1분씩 호명) | 12개 스피커 모두 호명된 스피커에서만 소리가 나고(다른 스피커는 80 dB 이상 낮음), 같은 파일의 E-AC-3 JOC 트랙 렌더와 가장 큰 스피커가 12/12 일치합니다. |
| E-AC-3 JOC 5.1.2 | 첫 액세스 유닛만 OpenJOC가 거부해 베드로 나오고, 나머지는 객체로 디코딩됩니다. |

확인하지 못한 것:

- TrueHD Atmos 시험 샘플의 객체는 모두 스피커 위치에 고정돼 있습니다. 움직이는 객체와 방 안쪽에 놓인 객체는 단위 시험으로만 확인했고, 실제 콘텐츠로는 확인하지 못했습니다.
- DTS:X의 대체 프레젠테이션(IMAX Enhanced 등 동적 객체 포함)은 합성 단위 시험으로만 확인했고, 실제 영화 디스크·샘플로는 확인하지 못했습니다(2026-12-07).
- E-AC-3 JOC에서 천장 객체로 실린 채널(TFL, TFR, TBL, TBR)은 OpenJOC가 맞는 스피커를 가장 크게 내지만 이웃 스피커에도 1.6 dB 낮게 함께 냅니다(−21.6 dB와 −23.2 dB). 바닥 채널은 이웃 스피커가 110 dB 넘게 낮습니다. OpenJOC 0.21.1의 희소 JOC 수정 전후로 값이 같았습니다(2026-12-07, 7.1.4 호명 파일).

샘플 시험이 쓰는 파일은 `samples/Audio Test Files/`에 이 이름으로 둡니다(git에 넣지 않습니다): `Dolby TrueHD 7.1.mkv`, `DTS-HD MA 5.1.mkv`, `DTS-HD MA 7.1.mkv`, `DTS-HD High Resolution 7.1.dtshd`, `DTS-X 7.1.4.mkv`, `Dolby Digital AC-3 5.1.mp4`, `Dolby Digital Plus E-AC-3 5.1.mp4`, `Dolby Digital Plus E-AC-3 7.1.mp4`, `Atmos test tones 1000Hz V4.mp4`, `Dolby Atmos test by Buzz_Buzz_Buzz_ - 7.1.4 master with 5.1 E-AC-3 bed.mp4`, `Dolby Atmos E-AC-3 5.1.2.mp4`, `Dolby Atmos TrueHD, E-AC-3 7.1.4.mkv`(모두 1.6 GB). 없는 파일의 시험은 건너뜁니다.

송출과 보정 측정의 시험은 실시간으로 돕니다.

- `tests/send.rs`는 송출기를 띄워 멀티캐스트를 받습니다. 송출기는 시작하자마자 무음을 보내므로, 패킷을 기다리기 전에 쌓인 것을 비웁니다.
- `tests/calibrate.rs`(`--ignored`, 몇 분)는 송출기의 RTP를 가짜 방이 받아 마이크로 쓰고, SECS 2R이 설계한 보정이 그 방을 되돌리는지 봅니다. 송출기가 측정을 거부하면(루프가 밀림) 5번까지 다시 잽니다.
- **VM에서 돌릴 때.** Apple `container` machine에서는 멀티캐스트를 컨테이너 네트워크로 내보내면 송출이 수백 ms씩 멈춰 측정이 매번 거부됐습니다. 시험 바이너리를 `cargo test --release --test calibrate --no-run`으로 만든 뒤, `docker run --network none --cap-add NET_ADMIN …` 안에서 `ip link set lo multicast on; ip route add 224.0.0.0/4 dev lo`를 하고 바이너리를 `--ignored`로 직접 실행하면 멀티캐스트가 루프백에만 돕니다. 네트워크가 없으면 rustup이 툴체인을 받지 못하므로 빌드는 네트워크가 있는 컨테이너에서 합니다. VM을 오래 켜 두면 대기 시간이 크게 늘어서, 다시 시작하는 편이 낫습니다.
- **Mac의 docker(socktainer)에서 돌릴 때(2026-12-07).** 위의 루프백 경로를 두면 `tests/send.rs`가 패킷을 하나도 받지 못합니다. 경로 없이 기본 네트워크로 돌리면 통과합니다. 보정 E2E는 socktainer에서 돌려 보지 않았습니다. 컨테이너 메모리 기본 한도(1 GiB)로는 빌드가 스왑에 갇히므로 `-m 6g`처럼 늘립니다.

## 성능

### Vero V

Vero V 실기에서 패키지 바이너리(armhf, `9ea1540`)로 실제 샘플을 `--layout 7.1.4`로 처리한 시간입니다(2026-12-11, 한 번씩 잼, Kodi는 멈춘 상태). 입력은 아래 M1 표처럼 FFmpeg `-f spdif`로 만든 60초입니다(AC-3와 DTS:X는 파일이 짧아 약 48초·42초).

| 포맷 | 처리 시간 | 실시간 대비 |
|---|---|---|
| AC-3 5.1 (약 48초) | 1.3초 | 약 38배 |
| E-AC-3 7.1 | 2.5초 | 약 24배 |
| DTS-HD MA 7.1 (`dca`) | 6.0초 | 약 10배 |
| DTS:X 7.1.4 (`dca`, 약 42초) | 5.3초 | 약 8배 |
| TrueHD 7.1 | 17.0초 | 약 3.5배 |
| TrueHD Atmos 7.1.4 (천장 구간) | 32.6초 | 약 1.8배 |
| E-AC-3 JOC 5.1.2 | 37.7초 (OpenJOC 그대로는 91초) | 약 1.6배 (0.66배) |
| E-AC-3 JOC 7.1.4 (천장 구간) | 45.9초 (OpenJOC 그대로는 111초) | 약 1.3배 (0.54배) |

- **E-AC-3 JOC는 atmos67이 고친 OpenJOC([`vendor/`](vendor/README.md))로 실시간을 따라갑니다(2026-12-11).** 위 두 줄은 그 바이너리(이 브랜치, armhf)로 잰 값이고 괄호 안은 crates.io의 OpenJOC 0.21.1 그대로입니다. Kodi로 두 Atmos 파일(5.1.2, 5.1 베드의 7.1.4 마스터)을 40초씩 틀었을 때 디코더가 실시간으로 입력을 읽었고, 베드로 내려가지 않았고(천장 채널 −34~−39 dBFS, RTP 순번 빠짐 0), 디코더는 여러 스레드를 합쳐 한 코어의 92~104 %를 썼습니다.
- OpenJOC 그대로는 Kodi에서 디코더가 실시간의 약 0.63배로만 입력을 읽어 루프백이 계속 언더런되고 소리가 3분의 1쯤 빠졌습니다. 그래서 OpenJOC가 2초 동안 실시간의 0.9배보다 오래 걸리면 그 스트림을 채널 베드(FFmpeg, 위 E-AC-3 7.1 줄의 속도)로 바꿔 재생하고 `Atmos decoding of this E-AC-3 stream takes N times real time; playing its channel bed`를 남깁니다. 고친 OpenJOC로는 이 전환이 일어나지 않았지만, 다른 프로그램이 CPU를 많이 쓸 때를 위해 그대로 둡니다. 전환될 때는 판정하는 동안 밀린 입력을 베드로 따라잡으면서 송출기가 앞선 만큼을 버리므로(`input ran N ms ahead; dropped it`, 실기에서 28·100·37 ms) 재생 시작 2~3초쯤에 한 번 짧게 건너뛰고, 그 뒤 디코더는 한 코어의 25~35 %를 씁니다. 디코더는 Kodi가 장치를 열 때마다 새로 뜨므로 다음 재생에서 다시 판정합니다. 오프라인으로 파일을 처리할 때도 같은 판정이 적용됩니다.
- OpenJOC 그대로의 실기 프로파일(`perf`, JOC 5.1.2 20초)에서는 시간의 38 %가 QMF(`ReferenceQmf64F64`의 합성 24 %, 분석 14 %, FFT 없이 64×128 복소 행렬곱을 f64로 직접 계산), 객체 렌더 좌표가 11 %, IMDCT가 9 %였습니다. 고친 내용은 [`vendor/README.md`](vendor/README.md)에 있습니다. 출력은 OpenJOC 그대로와 비트 단위로 같지 않지만(FFT의 반올림), M1 컨테이너에서 두 JOC 입력을 처리했을 때 32비트 출력 3,456만 샘플 중 329개와 87개만 달랐고 가장 큰 차이는 1.9×10⁻⁹, 채널 레벨은 0.01 dB까지 같았습니다(2026-12-11).
- 정적 aarch64 바이너리도 빠르지 않았습니다(위 "64비트 바이너리").
- TrueHD Atmos는 실시간의 약 1.8배로 따라가지만, Kodi 재생 중 디코더가 한 코어의 약 75 %를 썼습니다(옛 패키지). 여유가 크지 않습니다.

### M1 VM

Apple M1의 aarch64 Linux VM(Apple `container` machine)에서 릴리스 빌드로 실제 샘플 60초를 `--layout 7.1.4`로 처리한 시간입니다. 스레드 하나로 돌고, 세 번씩 잰 값입니다(초 단위).

| 포맷 | 처리 시간 | 실시간 대비 |
|---|---|---|
| DTS-HD MA 7.1 (FFmpeg 디코더 측정) | 1초 이하 | 60배 이상 |
| TrueHD 7.1 | 3초 | 약 20배 |
| E-AC-3 JOC 7.1.4 (천장 객체 구간) | 10초 | 약 5.8배 |
| TrueHD Atmos 7.1.4 | 4초 | 약 15배 |

AC-3와 Atmos가 아닌 E-AC-3도 1초 안팎입니다(1회 측정). DTS-HD MA 7.1 줄은 `dca` 크레이트로 옮기기 전 FFmpeg 디코더에서 잰 값이며, `dca` 기반 DTS-HD MA·DTS:X 7.1.4 속도는 아직 따로 재지 않았습니다(2026-12-07). TrueHD 두 줄은 `truehd`를 최적화해 빌드한 뒤(2026-11-25) 같은 VM에서 다시 잰 값이고, 최적화 전에는 각각 11~12초, 19초였습니다. 출력은 최적화 전과 바이트 단위로 같습니다. E-AC-3 JOC 줄은 OpenJOC를 0.21.1(QMF와 IMDCT를 PCM 비트를 바꾸지 않고 빠르게 한 버전)로 올린 뒤 Mac의 docker(socktainer)에서 잰 값입니다(2026-12-07). 같은 환경에서 이전 버전(커밋 `8934257`)은 15.3~16.5초였고, 샘플 시험의 채널 레벨은 두 버전이 같았습니다. 이전 버전에서는 시간의 약 36 %가 OpenJOC의 기준 구현 QMF, 약 11 %가 IMDCT였습니다.

- Vero V의 값은 위 "Vero V" 표입니다. 보정 DSP는 다른 프로세스라 다른 코어를 씁니다(아래 "보정 DSP").
- LTO와 `codegen-units=1`은 E-AC-3 JOC 처리 시간을 바꾸지 못했습니다.

### 보정 DSP

보정은 송출기 프로세스(`--aes67-send --dsp`)에서 디코더와 다른 코어로 돕니다. 같은 VM에서 `--dsp-only`로 60초 분량의 7.1.4 입력을 처리한 시간입니다. 스레드 하나로 돌았고, 세 번 잰 값입니다.

| 설계 | 처리 시간 | 실시간 대비 |
|---|---|---|
| 수동 베이스 매니지먼트 (서브 2대, 80 Hz) | 1.3초 | 약 45배 |
| SECS 2R 시험용 방 (저지연 모드, 채널당 FIR 2048탭과 PEQ 최대 16개, 서브 3대) | 6.6초 | 약 9배 |
| 같은 설계의 FIR을 65536탭으로 늘린 것 | 10.4초 | 약 5.8배 |

실기에서는 같은 명령으로 잽니다.

```sh
head -c $((60 * 48000 * 12 * 4)) /dev/zero | time atmos67 --layout 7.1.4 --dsp /var/lib/atmos67/design --dsp-only > /dev/null
```
- GPU·NPU·영상 코덱 가속기는 쓰지 않습니다. 오디오 디코딩은 순차적인 비트스트림 해석이 대부분이라 맞지 않습니다.

### 스피커 수와 부하

같은 VM에서 60초 분량을 처리한 시간입니다(2026-11-25, `truehd` 최적화 빌드, 한 번씩 잼). 24·32·48채널은 시험용으로 만든 링 배치입니다. VM이라 값이 흔들립니다. 같은 측정을 앞서 했을 때는 E-AC-3 JOC가 2채널 10.7초, 48채널 15.1초였습니다. E-AC-3 JOC 열은 OpenJOC 0.21.1 이전의 값입니다.

| 출력 채널 | TrueHD Atmos 7.1.4 | E-AC-3 JOC 5.1.2 | 수동 보정 DSP |
|---|---|---|---|
| 2 (2.0) | 4.0초 | 11.7초 | 0.07초 |
| 12 (7.1.4) | 3.8초 | 12.1초 | 0.39초 |
| 16 (9.1.6) | 3.8초 | 14.1초 | 0.36초 |
| 32 | 5.6초 | 18.1초 | |
| 48 | 4.9초 | 19.2초 | |

- 시간 대부분은 디코딩에 듭니다. 디코딩 시간은 스피커 수와 상관이 없습니다. 스피커 수에 비례하는 것은 렌더와 보정입니다. E-AC-3 JOC는 2채널에서 48채널로 늘리면 40~60 % 느려지고, TrueHD Atmos는 거의 그대로입니다.
- SECS 2R 보정은 채널 수와 FIR 길이에 비례합니다. 위 "보정 DSP"의 12채널 2048탭이 6.6초이므로 채널당 약 0.55초입니다.
- 송출량은 8채널 스트림 하나가 초당 1000패킷, 약 10 Mbit/s입니다. 48채널이어도 6개 스트림 60 Mbit/s라 기가비트 이더넷에는 여유가 큽니다.

그래서 Vero V에서 스피커를 몇 대까지 쓸 수 있는지는 채널 수보다 포맷이 정합니다. 가장 느린 E-AC-3 JOC는 고친 OpenJOC로 코어 4개를 나눠 써서 실시간의 1.3배 이상으로 돕니다(위 "Vero V", 2026-12-11, 7.1.4). OpenJOC 그대로는 스피커를 줄여도 실시간을 따라가지 못했습니다.

## 제약

- **HDCP**: 보호된 신호는 다루지 않습니다. HDCP 키가 없는 수신기에는 보호 소스가 신호를 보내지 않으며, 이 프로그램은 캡처 장치가 받아 ALSA로 내주는 오디오만 처리합니다.
- **HDMI 입력 하드웨어**: 보드에 HDMI 입력 포트와 그 ALSA 캡처 드라이버가 있어야 합니다. Orange Pi 5 계열은 모델마다 HDMI 입력 유무가 다르므로 확인이 필요합니다.
- **비트 단위 캡처**: HDMI 입력 드라이버가 캡처 데이터를 변형 없이(리샘플·볼륨·믹싱 없이) 내줘야 비트스트림이 살아남습니다. 실기에서 확인하지 않았습니다.
- **EDID**: 소스가 원하는 포맷을 보내려면 HDMI 입력의 EDID가 그 포맷 지원을 알려야 합니다.
