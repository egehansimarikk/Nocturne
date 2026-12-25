//! WASAPI aygıtını ve COM nesnelerini yalnızca ses işçisi kullanır.
//! HTTP, seek ve çözme ayrı iş parçacığındadır (`native_player.rs`).
use super::*;
use crate::audio_core::{AudioSink, DspState};
use crate::native_player::{Player, Progress};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
    Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_SHAREMODE_EXCLUSIVE,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, IAudioClient,
        IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    },
    System::{
        Com::{CLSCTX_ALL, CoCreateInstance},
        Threading::{
            AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
            WaitForSingleObject,
        },
    },
};
use windows::core::{HSTRING, w};

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
struct ProAudio(HANDLE);
impl Drop for ProAudio {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

impl ProAudio {
    /// MMCSS olmadan da çalınır (ör. hizmet kapalı); yalnızca kesilme riski artar.
    fn register() -> Option<Self> {
        match unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0) } {
            Ok(handle) => Some(Self(handle)),
            Err(error) => {
                eprintln!("[Nocturne] MMCSS kaydı yapılamadı: {error}");
                None
            }
        }
    }
}

/// Exclusive biçim adayları (kap, anlamlı bit): önce en yüksek çözünürlük. EQ, ses
/// düzeyi ve yeniden örnekleme 16 bitten fazlasını üretir; 16-bit kaynak ise daha
/// geniş kapta kayıpsız durur.
const EXCLUSIVE_FORMATS: [(usize, usize); 6] =
    [(32, 24), (24, 24), (32, 32), (16, 16), (24, 16), (32, 16)];
/// Çalışmaya başlayan akış bu kadar kare ilerlettiyse deneme sayacı sıfırlanır.
const HEALTHY_SECS: u64 = 5;
const MAX_ATTEMPTS: u32 = 4;
/// Sürücü bu süre olay göndermezse aygıt kaybolmuş sayılır.
const EVENT_TIMEOUT_MS: u32 = 2000;

struct WasapiSink {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: Event,
    frames: u32,
    channels: usize,
    rate: u32,
    format: OutputFormat,
    exclusive: bool,
}

impl AudioSink for WasapiSink {
    type Config<'a> = (&'a EngineShared, bool, bool);
    type Error = anyhow::Error;
    fn open((shared, exclusive, default): Self::Config<'_>) -> anyhow::Result<Self> {
        let selected = if default {
            None
        } else {
            lock(&shared.selected_device_id).clone()
        };
        let device = find_target_device(&selected)?;
        let negotiation = device.get_iaudioclient()?;
        let mix = negotiation.get_mixformat()?;
        let rate = mix.get_samplespersec();
        let mix_channels = mix.get_nchannels() as usize;
        anyhow::ensure!(mix_channels > 0 && (8000..=768000).contains(&rate));
        let wave = if exclusive {
            [mix_channels, 2]
                .into_iter()
                .flat_map(|channels| {
                    EXCLUSIVE_FORMATS.map(|(width, bits)| {
                        WaveFormat::new(
                            width,
                            bits,
                            &SampleType::Int,
                            rate as usize,
                            channels,
                            channel_mask_for(channels),
                        )
                    })
                })
                .find(|f| matches!(negotiation.is_supported(f, &ShareMode::Exclusive), Ok(None)))
                .ok_or_else(|| anyhow::anyhow!("Exclusive PCM desteklenmiyor"))?
        } else {
            anyhow::ensure!(
                negotiation
                    .is_supported(&mix, &ShareMode::Shared)?
                    .is_none()
            );
            mix
        };
        let channels = wave.get_nchannels() as usize;
        let period = if exclusive {
            negotiation.calculate_aligned_period_near(100_000, Some(128), &wave)?
        } else {
            0
        };
        let width = wave.get_bitspersample();
        let valid = wave.get_validbitspersample();
        let format = OutputFormat {
            container_bits: width,
            valid_bits: if valid == 0 { width } else { valid },
            float: wave.get_subformat()? == SampleType::Float,
        };
        anyhow::ensure!(
            matches!(width, 16 | 24 | 32)
                && format.valid_bits <= width
                && (!format.float || width == 32)
                && wave.get_blockalign() as usize == channels * (width as usize / 8)
        );

        // wasapi 0.16'nın olay tanıtıcısı dışarı açılmıyor. Sahipliği ve
        // GetBuffer/ReleaseBuffer çiftini doğrudan Win32 ile yönetiyoruz.
        let id = HSTRING::from(device.get_id()?);
        let event = Event(unsafe { CreateEventW(None, false, false, None)? });
        let (client, render, frames) = unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let endpoint = devices.GetDevice(&id)?;
            let initialize = |period: i64| -> windows::core::Result<(IAudioClient, _)> {
                let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
                // Her iki windows sürümü de Win32 WAVEFORMATEX ABI'sini kullanır.
                let result = client.Initialize(
                    if exclusive {
                        AUDCLNT_SHAREMODE_EXCLUSIVE
                    } else {
                        AUDCLNT_SHAREMODE_SHARED
                    },
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    period,
                    period,
                    std::ptr::from_ref(wave.as_waveformatex_ref()).cast(),
                    None,
                );
                Ok((client, result))
            };
            let (mut client, mut result) = initialize(period)?;
            if exclusive
                && matches!(&result, Err(e) if e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED)
            {
                // Sürücü hizalı boyutu bildirir; istemci yeniden etkinleştirilmelidir.
                let aligned = aligned_period(client.GetBufferSize()?, rate);
                (client, result) = initialize(aligned)?;
            }
            result?;
            client.SetEventHandle(event.0)?;
            (
                client.clone(),
                client.GetService::<IAudioRenderClient>()?,
                client.GetBufferSize()?,
            )
        };
        // İlk olayı beklemeden önce aygıtı sessizlikle hazırla.
        unsafe {
            render.GetBuffer(frames)?;
            render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        }
        let mode = if exclusive {
            OutputShareMode::Exclusive
        } else {
            OutputShareMode::Shared
        };
        let label = format.label();
        *lock(&shared.diagnostics) = AudioDiagnostics {
            badge: AudioEngine::format_badge(rate as usize, &label, mode) + " • Native",
            active_device_name: device.get_friendlyname().unwrap_or_default(),
            active_mode: mode,
            exclusive_verified: exclusive,
            sample_rate: rate as usize,
            bit_depth: format.valid_bits as usize,
            format_label: label,
            channels,
            eq_active: shared.eq_enabled.load(Ordering::Relaxed)
                || shared.spatial.active_mode() != SpatialMode::Off,
            status_detail: "Native WASAPI".into(),
        };
        Ok(Self {
            client,
            render,
            event,
            frames,
            channels,
            rate,
            format,
            exclusive,
        })
    }
    fn pause(&self) -> anyhow::Result<()> {
        unsafe { self.client.Stop()? };
        Ok(())
    }
    fn resume(&self) -> anyhow::Result<()> {
        unsafe { self.client.Start()? };
        Ok(())
    }
}

/// `frames` karelik tamponun 100 ns birimindeki periyodu (en yakına yuvarlanır).
fn aligned_period(frames: u32, rate: u32) -> i64 {
    let rate = i64::from(rate.max(1));
    (i64::from(frames) * 10_000_000 + rate / 2) / rate
}

enum Exit {
    Interrupted,
    Ended,
    Failed,
    Lost,
}

impl WasapiSink {
    // MMCSS bölgesi. Yalnızca olay bekleme, atomikler, DSP ve WASAPI: kilit, bellek
    // ayırma ve G/Ç yoktur (`Player::render` testleri bunu doğrular).
    fn render(
        &self,
        shared: &EngineShared,
        player: &mut Player,
        dsp: &mut DspState,
        rendered: &mut u64,
    ) -> windows::core::Result<Exit> {
        let stride = self.format.container_bits as usize / 8 * self.channels;
        // Son gerçek kareden sonra aygıta yazılan sessizlik.
        let mut trailing = 0u32;
        loop {
            // Sürücü kaybolduğunda olay hiç gelmeyebilir. Zaman aşımı
            // yalnızca kopma hatasıdır, hiçbir zaman ses saatini sürmez.
            if unsafe { WaitForSingleObject(self.event.0, EVENT_TIMEOUT_MS) } != WAIT_OBJECT_0 {
                return Ok(Exit::Lost);
            }
            if shared.restart_flag.load(Ordering::Acquire) {
                return Ok(Exit::Interrupted);
            }
            let count = if self.exclusive {
                self.frames
            } else {
                self.frames
                    .saturating_sub(unsafe { self.client.GetCurrentPadding()? })
            };
            if count == 0 {
                continue;
            }
            let gains = std::array::from_fn(|i| {
                f32::from_bits(shared.native_bands[i].load(Ordering::Relaxed))
            });
            if gains != dsp.gains_db {
                dsp.gains_db = gains;
                dsp.rebuild_filters();
            }
            dsp.eq_enabled = shared.eq_enabled.load(Ordering::Relaxed);
            dsp.preamp_db = f32::from_bits(shared.preamp_db.load(Ordering::Relaxed));
            // SAFETY: GetBuffer doğrulanan blok genişliğinde `count` kare verir;
            // tampon ReleaseBuffer'a kadar yalnızca bizimdir.
            let data = unsafe {
                std::slice::from_raw_parts_mut(
                    self.render.GetBuffer(count)?,
                    count as usize * stride,
                )
            };
            let progress = player.render(data, self.format, self.channels, self.rate, dsp);
            unsafe {
                self.render.ReleaseBuffer(count, 0)?;
            }
            *rendered += u64::from(count);
            match progress {
                Progress::Playing => trailing = 0,
                Progress::Failed => return Ok(Exit::Failed),
                Progress::Drained => {
                    // Son kareler aygıt tamponundan (exclusive'de iki tampon) çıkmadan
                    // akış durdurulursa parçanın sonu kırpılır.
                    trailing = trailing.saturating_add(count);
                    if trailing >= self.frames.saturating_mul(2) {
                        return Ok(Exit::Ended);
                    }
                }
            }
        }
    }
}

pub(super) enum Outcome {
    /// Rota, mod ya da aygıt değişti; parça (varsa) oynatıcıda durur.
    Interrupted,
    /// Oynatıcıda çalınacak bir şey kalmadı.
    Finished,
}

/// Oynatıcıdaki parçayı bitene ya da rota değişene kadar çalar. Aygıt kopunca
/// parça ve tamponu korunur, ses duyulan konumdan sürer.
pub(super) fn run(shared: &EngineShared, player: &mut Player, exclusive: bool) -> Outcome {
    let mut attempt = 0;
    while attempt < MAX_ATTEMPTS {
        if shared.restart_flag.load(Ordering::Acquire) {
            return Outcome::Interrupted;
        }
        if attempt > 0 {
            thread::sleep(Duration::from_millis(150 * u64::from(attempt)));
        }
        // Biçimi değişen aygıt da "geçersiz" olur ama yerindedir: varsayılana ancak
        // seçili aygıt ikinci kez açılamazsa geçilir.
        let use_default = attempt > 1;
        attempt += 1;
        *lock(&shared.native_target) = Some(target_device_id(shared));
        let opened = WasapiSink::open((shared, exclusive, use_default)).or_else(|err| {
            if exclusive {
                eprintln!("[Nocturne] Exclusive açılamadı, Shared deneniyor: {err}");
                WasapiSink::open((shared, false, use_default))
            } else {
                Err(err)
            }
        });
        let sink = match opened {
            Ok(sink) => sink,
            Err(error) => {
                eprintln!("[Nocturne] WASAPI çıkışı açılamadı: {error}");
                continue;
            }
        };
        // Çözücüler hız değiştiyse duyulan konumdan yeniden üretir.
        shared.native_rate.store(sink.rate, Ordering::Release);
        let mut dsp = DspState::new(sink.rate, shared.spatial.clone());
        let mut rendered = 0;
        let result = {
            let _priority = ProAudio::register();
            sink.start().and_then(|()| {
                sink.render(shared, player, &mut dsp, &mut rendered)
                    .map_err(Into::into)
            })
        };
        let _ = sink.stop();
        if rendered >= u64::from(sink.rate) * HEALTHY_SECS {
            attempt = 1;
        }
        match result {
            Ok(Exit::Interrupted) => return Outcome::Interrupted,
            Ok(Exit::Failed) => return Outcome::Finished,
            Ok(Exit::Ended) => {
                if let Some(track) = player.track() {
                    track.mark_ended();
                }
                return Outcome::Finished;
            }
            Ok(Exit::Lost) => eprintln!("[Nocturne] Ses aygıtı yanıt vermiyor"),
            // AUDCLNT_E_DEVICE_INVALIDATED, RESOURCES_INVALIDATED, SERVICE_NOT_RUNNING…
            Err(error) => eprintln!("[Nocturne] WASAPI akışı koptu: {error}"),
        }
    }
    if let Some(track) = player.track() {
        track.mark_failed();
    }
    Outcome::Finished
}
