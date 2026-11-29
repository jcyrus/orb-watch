#!/bin/sh
# Exact ALSA mixer routing for Samsung Galaxy Watch SM-R800 (Exynos9110-Sound / COD9005X).
# Extracted from galaxy-watch-wearos/src/hal/audio_r800.c.
# Usage: audio-ctl.sh {spk-on|spk-off|mic-on|mic-off}
set -eu

case "${1:-}" in
    spk-on)
        amixer -q -c 0 sset 'ABOX SPUS IN0' 'RDMA'
        amixer -q -c 0 sset 'ABOX SPUS OUT0' 'SIFS0'
        amixer -q -c 0 sset 'ABOX UAIF0 SPK' 'SIFS0'
        amixer -q -c 0 sset 'Codec Enable' 1
        amixer -q -c 0 sset 'SPK SPK On' 1
        amixer -q -c 0 sset 'DAC Soft Mute' 0
        ;;
    spk-off)
        amixer -q -c 0 sset 'SPK SPK On' 0
        ;;
    mic-on)
        amixer -q -c 0 sset 'ABOX UAIF0 width' 16
        amixer -q -c 0 sset 'ABOX UAIF0 channel' 2
        amixer -q -c 0 sset 'ABOX UAIF0 rate' 48000
        amixer -q -c 0 sset 'ABOX SPUM ASRC1' 'On'
        amixer -q -c 0 sset 'ABOX RECP PIFS0' 1
        amixer -q -c 0 sset 'ABOX SIFM0' 'WDMA'
        amixer -q -c 0 sset 'ABOX NSRC0' 'UAIF0'
        amixer -q -c 0 sset 'Codec Enable' 1
        amixer -q -c 0 sset 'DMIC Bias' 1
        amixer -q -c 0 sset 'DMIC1 Switch' 1
        amixer -q -c 0 sset 'DMIC1 DMIC1 On' 1
        amixer -q -c 0 sset 'ADC Digital Mute' 0
        amixer -q -c 0 sset 'ADC Left Gain' 234
        amixer -q -c 0 sset 'ADC Right Gain' 234
        amixer -q -c 0 sset 'DMIC1 Volume' '3'
        ;;
    mic-off)
        amixer -q -c 0 sset 'DMIC1 DMIC1 On' 0
        amixer -q -c 0 sset 'DMIC1 Switch' 0
        ;;
    *)
        echo "usage: $0 {spk-on|spk-off|mic-on|mic-off}" >&2
        exit 2
        ;;
esac
