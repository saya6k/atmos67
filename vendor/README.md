# 고친 OpenJOC 크레이트

[OpenJOC](https://github.com/chyinan/OpenJOC) 0.21.1(Apache-2.0, crates.io에 올라온 그대로)의 크레이트 4개를 고쳐서 여기 두었고, 최상위 `Cargo.toml`의 `[patch.crates-io]`가 이 사본을 쓰게 합니다. OpenJOC 그대로는 Vero V(Cortex-A55)에서 E-AC-3 JOC를 실시간의 0.54~0.66배로밖에 디코딩하지 못해서 고쳤습니다(README "성능 > Vero V"). 고친 곳에는 소스에 `atmos67 patch` 주석을 달았고, 나머지 파일은 crates.io 패키지와 같습니다. crates.io 패키지에는 라이선스 파일이 없어서 각 크레이트에 Apache-2.0 전문(`LICENSE`)을 넣었습니다.

| 크레이트 | 고친 파일 | 내용 | 출력 |
|---|---|---|---|
| `openjoc-qmf` | `src/lib.rs` | 64밴드 복소 QMF 분석·합성(ETSI TS 103 420 7절)의 합을 128점 FFT(`rustfft`)로 계산합니다. 직접 계산하던 코드는 시험용으로만 남겨 FFT 결과와 비교합니다. | 반올림만 다름 |
| `openjoc-eac3` | `src/transform.rs` | IMDCT 안의 역 DFT(긴 블록 128점, 짧은 블록 64점)를 FFT로 계산합니다. 직접 계산하던 코드는 시험용으로 남겼습니다. | 반올림만 다름 |
| `openjoc-joc` | `src/decoder.rs` | 모든 객체의 계수를 차례로 해석한 뒤, 객체마다 보간·행렬 재구성·QMF 합성을 코어에 나눠 돌립니다. 입력 채널의 QMF 분석도 채널별로 나눕니다(`std::thread::scope`). | 비트 단위로 같음 |
| `openjoc-joc` | `src/reconstruction.rs` | 행렬 보간에서 밴드 매핑을 한 번만 구하고, 재구성 합을 인덱스 대신 반복자로 돌립니다. 합하는 순서는 그대로입니다. | 비트 단위로 같음 |
| `openjoc-scene` | `src/joc_spatial_bridge.rs` | 객체 렌더를 샘플 단위가 아니라 평면 단위로 돌리고, 바뀌지 않는 게인은 샘플마다 스케줄러를 거치지 않습니다. 출력 샘플마다 좌표를 합하는 순서는 그대로입니다. | 비트 단위로 같음 |

`openjoc-qmf`와 `openjoc-eac3`는 `rustfft`·`num-complex`에 의존하게 됐습니다. 둘 다 atmos67이 이미 쓰던 것(`realfft`를 거쳐)이라 새 크레이트는 없습니다.

`openjoc-joc`에서 객체 하나의 계수 해석 오류와 다른 객체의 보간 오류가 함께 있으면, 원래는 앞 객체의 오류를 냈지만 지금은 계수 해석 오류를 먼저 냅니다. 시간 측정(`enable_reconstruction_timing`)에서 객체별 보간·재구성·합성 시간은 스레드마다 잰 것을 더한 값입니다.

## 확인한 것 (2026-12-11)

- 크레이트 4개의 자체 시험(직접 계산과 FFT를 비교하는 새 시험 포함)과 atmos67의 단위·E2E 시험이 통과합니다. 샘플 시험은 M1 컨테이너에서 12개 중 11개가 통과했고, 나머지 하나(DTS-HD High Resolution)는 컨테이너의 FFmpeg 4.3이 그 파일을 IEC 61937로 묶지 못해 `main`에서도 실패합니다.
- 비트 단위로 같다고 적은 변경은 Vero V에서 FFT만 넣은 바이너리와 출력 파일이 `cmp`로 같았습니다.
- FFT로 바꾼 뒤의 출력은 OpenJOC 그대로와 비교해 32비트 출력 3,456만 샘플 가운데 329개(5.1.2)와 87개(7.1.4)만 달랐고, 가장 큰 차이는 1.9×10⁻⁹, 채널 레벨은 0.01 dB까지 같았습니다.

## 갱신

OpenJOC를 올릴 때는 새 버전의 크레이트를 crates.io에서 받아 이 디렉터리를 바꾸고, 위 표의 변경을 다시 적용하거나 upstream에 들어갔으면 `[patch.crates-io]`에서 뺍니다.
