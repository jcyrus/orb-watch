import Foundation

/// Canonical Intel/DVI 4-bit IMA-ADPCM codec matching `orb-watch/src/ai/adpcm.rs` bit-for-bit.
///
/// Block wire format:
/// `[i16 sample0 LE (2B)][u8 stepIndex (1B)][u8 flags (1B)][packed nibbles...]`
/// - `flags & 0x01 == 1` indicates `(sampleCount - 1)` is odd (high nibble of final byte is padding).
public enum ImaAdpcmTables {
    public static let indexTable: [Int] = [
        -1, -1, -1, -1, 2, 4, 6, 8,
        -1, -1, -1, -1, 2, 4, 6, 8,
    ]

    public static let stepTable: [Int32] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17,
        19, 21, 23, 25, 28, 31, 34, 37, 41, 45,
        50, 55, 60, 66, 73, 80, 88, 97, 107, 118,
        130, 143, 157, 173, 190, 209, 230, 253, 279, 307,
        337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
        876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
        2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358,
        5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899,
        15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
    ]
}

public final class ImaAdpcmEncoder {
    private var stepIndex: Int = 0

    public init() {}

    public func encodeBlock(pcmS16LE: Data) -> Data {
        let sampleCount = pcmS16LE.count / 2
        guard sampleCount >= 1 else { return Data() }

        return pcmS16LE.withUnsafeBytes { raw -> Data in
            let base = raw.bindMemory(to: UInt8.self)
            func readSample(_ i: Int) -> Int16 {
                let lo = UInt16(base[i * 2])
                let hi = UInt16(base[i * 2 + 1])
                return Int16(bitPattern: lo | (hi << 8))
            }

            let s0 = readSample(0)
            var predictor = Int32(s0)
            let headerStepIndex = UInt8(clamping: stepIndex)
            let nibbleCount = sampleCount - 1
            let flags: UInt8 = (nibbleCount & 1) == 1 ? 0x01 : 0x00

            var out = Data(capacity: 4 + (nibbleCount + 1) / 2)
            let s0Bits = UInt16(bitPattern: s0)
            out.append(UInt8(s0Bits & 0xFF))
            out.append(UInt8((s0Bits >> 8) & 0xFF))
            out.append(headerStepIndex)
            out.append(flags)

            var packedByte: UInt8 = 0
            var haveLowNibble = false

            for i in 1..<sampleCount {
                let sample = Int32(readSample(i))
                let step = ImaAdpcmTables.stepTable[stepIndex]
                var diff = sample - predictor
                var code: Int = 0
                if diff < 0 {
                    code = 8
                    diff = -diff
                }
                var vpdiff = step >> 3
                if diff >= step {
                    code |= 4
                    diff -= step
                    vpdiff += step
                }
                let step2 = step >> 1
                if diff >= step2 {
                    code |= 2
                    diff -= step2
                    vpdiff += step2
                }
                let step4 = step >> 2
                if diff >= step4 {
                    code |= 1
                    vpdiff += step4
                }

                if (code & 8) != 0 {
                    predictor -= vpdiff
                } else {
                    predictor += vpdiff
                }
                if predictor > 32767 { predictor = 32767 }
                if predictor < -32768 { predictor = -32768 }

                stepIndex = max(0, min(88, stepIndex + ImaAdpcmTables.indexTable[code]))

                let nibble = UInt8(code & 0x0F)
                if !haveLowNibble {
                    packedByte = nibble
                    haveLowNibble = true
                } else {
                    packedByte |= (nibble << 4)
                    out.append(packedByte)
                    packedByte = 0
                    haveLowNibble = false
                }
            }

            if haveLowNibble {
                out.append(packedByte)
            }
            return out
        }
    }
}

public enum ImaAdpcmDecoder {
    public static func decodeBlock(_ block: Data) -> Data {
        guard block.count >= 4 else { return Data() }

        return block.withUnsafeBytes { raw -> Data in
            let b = raw.bindMemory(to: UInt8.self)
            let s0Bits = UInt16(b[0]) | (UInt16(b[1]) << 8)
            let s0 = Int16(bitPattern: s0Bits)
            var predictor = Int32(s0)
            var stepIndex = min(Int(b[2]), 88)
            let oddLast = (b[3] & 0x01) != 0
            let payloadBytes = b.count - 4
            let nibbleCount = max(0, payloadBytes * 2 - (oddLast && payloadBytes > 0 ? 1 : 0))

            var out = Data(capacity: (1 + nibbleCount) * 2)
            out.append(b[0])
            out.append(b[1])

            for n in 0..<nibbleCount {
                let byteVal = b[4 + (n / 2)]
                let code = Int((n & 1) == 0 ? (byteVal & 0x0F) : ((byteVal >> 4) & 0x0F))
                let step = ImaAdpcmTables.stepTable[stepIndex]
                var vpdiff = step >> 3
                if (code & 4) != 0 { vpdiff += step }
                if (code & 2) != 0 { vpdiff += step >> 1 }
                if (code & 1) != 0 { vpdiff += step >> 2 }
                if (code & 8) != 0 {
                    predictor -= vpdiff
                } else {
                    predictor += vpdiff
                }
                if predictor > 32767 { predictor = 32767 }
                if predictor < -32768 { predictor = -32768 }
                stepIndex = max(0, min(88, stepIndex + ImaAdpcmTables.indexTable[code]))

                let sampleBits = UInt16(bitPattern: Int16(predictor))
                out.append(UInt8(sampleBits & 0xFF))
                out.append(UInt8((sampleBits >> 8) & 0xFF))
            }
            return out
        }
    }
}

/// Encodes raw 16 kHz mono S16_LE PCM bytes into a standard 44-byte RIFF/WAVE container.
public func pcm16kMonoToWav(_ pcm: Data) -> Data {
    let dataLen = UInt32(pcm.count)
    let riffLen = 36 &+ dataLen
    var wav = Data(capacity: 44 + pcm.count)
    wav.append(contentsOf: "RIFF".utf8)
    appendLE(&wav, riffLen)
    wav.append(contentsOf: "WAVE".utf8)
    wav.append(contentsOf: "fmt ".utf8)
    appendLE(&wav, UInt32(16))
    appendLE(&wav, UInt16(1))
    appendLE(&wav, UInt16(1))
    appendLE(&wav, UInt32(16_000))
    appendLE(&wav, UInt32(32_000))
    appendLE(&wav, UInt16(2))
    appendLE(&wav, UInt16(16))
    wav.append(contentsOf: "data".utf8)
    appendLE(&wav, dataLen)
    wav.append(pcm)
    return wav
}

private func appendLE<T: FixedWidthInteger>(_ data: inout Data, _ value: T) {
    var le = value.littleEndian
    withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
}
