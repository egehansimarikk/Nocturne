//! İki ses motorunun da kullandığı çıkış biçimi etiketi.

/// Açılan akışın örnek biçimi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputFormat {
    /// Anlamlı bit sayısı (ör. WASAPI'de 32-bit kap içinde 24).
    pub valid_bits: u16,
    /// Örnek başına kap genişliği.
    pub container_bits: u16,
    pub float: bool,
}

impl OutputFormat {
    /// "16-bit", "32-bit", "32-bit float" ya da "24/32-bit" (32-bit kapta 24 bit).
    pub fn label(self) -> String {
        let container = self.container_bits;
        if self.float {
            format!("{container}-bit float")
        } else if self.valid_bits > 0 && self.valid_bits < container {
            format!("{}/{container}-bit", self.valid_bits)
        } else {
            format!("{container}-bit")
        }
    }
}

#[cfg(any(target_os = "windows", test))]
impl OutputFormat {
    /// WAVEFORMATEXTENSIBLE'da anlamlı bitler kabın soluna hizalanır.
    pub(crate) fn write_pcm(self, sample: f32, out: &mut [u8]) {
        let sample = if sample.is_finite() {
            sample.clamp(-1., 1.)
        } else {
            0.
        };
        if self.float {
            out.copy_from_slice(&sample.to_le_bytes());
            return;
        }
        let scale = 1i64 << (self.valid_bits - 1);
        let value = ((sample as f64 * scale as f64).round() as i64).clamp(-scale, scale - 1);
        let aligned = value << (self.container_bits - self.valid_bits);
        out.copy_from_slice(&aligned.to_le_bytes()[..out.len()]);
    }
    /// Tamponu `next`'ten gelen karelerle doldurur; `None`'dan sonrası sessizliktir.
    /// Yazılan kare sayısını döndürür: sessizlik oynatma konumuna eklenmez.
    pub(crate) fn render_pcm(
        self,
        data: &mut [u8],
        channels: usize,
        mut next: impl FnMut() -> Option<crate::audio_core::Frame>,
    ) -> u64 {
        let bytes = self.container_bits as usize / 8;
        let stride = bytes * channels;
        data.fill(0);
        let mut consumed = 0;
        for frame in data.chunks_exact_mut(stride) {
            let Some((l, r)) = next() else { break };
            if channels == 1 {
                self.write_pcm((l + r) * 0.5, frame);
            } else {
                self.write_pcm(l, &mut frame[..bytes]);
                self.write_pcm(r, &mut frame[bytes..bytes * 2]);
            }
            consumed += 1;
        }
        consumed
    }
}

#[cfg(test)]
mod tests {
    use super::OutputFormat;

    #[test]
    fn labels_distinguish_container_valid_bits_and_float() {
        let label = |valid_bits, container_bits, float| {
            OutputFormat {
                valid_bits,
                container_bits,
                float,
            }
            .label()
        };
        assert_eq!(label(16, 16, false), "16-bit");
        assert_eq!(label(32, 32, false), "32-bit");
        assert_eq!(label(24, 32, false), "24/32-bit");
        assert_eq!(label(32, 32, true), "32-bit float");
        assert_eq!(label(0, 24, false), "24-bit");
    }

    #[test]
    fn pcm_is_left_aligned_and_saturates() {
        for width in [16, 24, 32] {
            let fmt = OutputFormat {
                container_bits: width,
                valid_bits: 16,
                float: false,
            };
            let mut data = vec![0xff; width as usize / 8];
            for (x, expected) in [(-1., i16::MIN), (0.5, 16384), (1., i16::MAX)] {
                fmt.write_pcm(x, &mut data);
                let (padding, pcm) = data.split_at(data.len() - 2);
                assert!(padding.iter().all(|&v| v == 0));
                assert_eq!(pcm, expected.to_le_bytes());
            }
        }
    }

    #[test]
    fn missing_frames_are_silent_and_not_counted() {
        let fmt = OutputFormat {
            container_bits: 32,
            valid_bits: 32,
            float: true,
        };
        let mut data = [0xff; 32];
        let mut frames = [(0.25, -0.125)].into_iter();
        assert_eq!(fmt.render_pcm(&mut data, 4, || frames.next()), 1);
        assert_eq!(data[..4], 0.25f32.to_le_bytes());
        assert_eq!(data[4..8], (-0.125f32).to_le_bytes());
        assert_eq!(data[8..], [0; 24]);
        assert_eq!(fmt.render_pcm(&mut data, 4, || None), 0);
        assert_eq!(data, [0; 32]);
    }

    #[test]
    fn mono_output_mixes_both_channels() {
        let fmt = OutputFormat {
            container_bits: 24,
            valid_bits: 24,
            float: false,
        };
        let mut data = [0u8; 3];
        fmt.render_pcm(&mut data, 1, || Some((0.5, 0.0)));
        assert_eq!(data, [0, 0, 0x20]);
    }
}
