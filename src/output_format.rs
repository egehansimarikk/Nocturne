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
}
