use crate::{
    effects::{Effect, Processor},
    stream::RadioReader,
};
use anyhow::{Context, Result, bail};
use rodio::{
    OutputStreamBuilder, Sink, Source, buffer::SamplesBuffer, source::UniformSourceIterator,
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use symphonia::core::{
    audio::SampleBuffer, codecs::DecoderOptions, errors::Error, formats::FormatOptions,
    io::MediaSourceStream, meta::MetadataOptions, probe::Hint,
};

#[derive(Clone)]
pub struct Levels {
    pub left: f32,
    pub right: f32,
    pub samples: Vec<f32>,
    pub updated: std::time::Instant,
}
impl Default for Levels {
    fn default() -> Self {
        Self {
            left: 0.,
            right: 0.,
            samples: vec![],
            updated: std::time::Instant::now(),
        }
    }
}
pub struct AudioEvent {
    pub generation: u64,
    pub result: Result<String, String>,
}
struct PlaybackSettings {
    volume: AtomicU8,
    effect: AtomicU8,
}
pub struct Player {
    cancel: Arc<AtomicBool>,
    settings: Arc<PlaybackSettings>,
    sink: Arc<Mutex<Option<Arc<Sink>>>>,
    pub levels: Arc<Mutex<Levels>>,
    pub generation: u64,
    threads: Vec<thread::JoinHandle<()>>,
}
impl Player {
    pub fn new(volume: u8) -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            settings: Arc::new(PlaybackSettings {
                volume: AtomicU8::new(volume),
                effect: AtomicU8::new(Effect::Original as u8),
            }),
            sink: Arc::new(Mutex::new(None)),
            levels: Arc::new(Mutex::new(Levels::default())),
            generation: 0,
            threads: vec![],
        }
    }
    pub fn play(&mut self, url: String, proxy: String, tx: mpsc::Sender<AudioEvent>) {
        self.stop();
        self.threads.retain(|t| !t.is_finished());
        self.cancel = Arc::new(AtomicBool::new(false));
        self.generation += 1;
        let generation = self.generation;
        let cancel = self.cancel.clone();
        let settings = self.settings.clone();
        let sink_slot = self.sink.clone();
        let levels = self.levels.clone();
        self.threads.push(thread::spawn(move || {
            let result = play_inner(
                &url,
                &proxy,
                cancel.clone(),
                settings,
                sink_slot,
                levels,
                || {
                    let _ = tx.send(AudioEvent {
                        generation,
                        result: Ok("正在播放".into()),
                    });
                },
            );
            if !cancel.load(Ordering::Relaxed) {
                let message = match result {
                    Ok(()) => "直播已结束，可重试或换线路".into(),
                    Err(e) => redact_error(&format!("{e:#}"), &url, &proxy),
                };
                let _ = tx.send(AudioEvent {
                    generation,
                    result: Err(message),
                });
            }
        }));
    }
    pub fn volume(&self, value: u8) {
        self.settings.volume.store(value, Ordering::Relaxed);
    }
    pub fn set_effect(&self, effect: Effect) {
        self.settings.effect.store(effect as u8, Ordering::Relaxed);
    }
    pub fn stop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.generation += 1;
        if let Ok(mut guard) = self.sink.lock()
            && let Some(sink) = guard.take()
        {
            sink.stop()
        }
        if let Ok(mut levels) = self.levels.lock() {
            *levels = Levels::default();
        }
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
fn redact_error(text: &str, url: &str, proxy: &str) -> String {
    let mut text = text.replace(url, "[直播地址]");
    if !proxy.is_empty() {
        text = text.replace(proxy, "[代理地址]");
        if let Ok(u) = url::Url::parse(proxy)
            && let Some(pass) = u.password()
        {
            text = text.replace(pass, "***")
        }
    }
    text.chars().take(500).collect()
}
fn play_inner(
    url: &str,
    proxy: &str,
    cancel: Arc<AtomicBool>,
    settings: Arc<PlaybackSettings>,
    sink_slot: Arc<Mutex<Option<Arc<Sink>>>>,
    levels: Arc<Mutex<Levels>>,
    started: impl FnOnce(),
) -> Result<()> {
    let reader = RadioReader::open(url, proxy, cancel.clone()).context("直播连接失败")?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let mss = MediaSourceStream::new(Box::new(reader), Default::default());
    let mut format = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .context("无法识别音频格式")?
        .format;
    let track = format.default_track().context("没有可播放音轨")?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .context("此音频编码尚不支持，请更换线路")?;
    let mut output = OutputStreamBuilder::open_default_stream().context("无法打开声音设备")?;
    output.log_on_drop(false);
    let (sink, source) = Sink::new();
    let sink = Arc::new(sink);
    let channels = output.config().channel_count();
    let rate = output.config().sample_rate();
    let source = Metered::new(UniformSourceIterator::new(source, channels, rate), levels);
    output
        .mixer()
        .add(EffectsOutput::new(source, settings, cancel.clone()));
    {
        let mut slot = sink_slot.lock().unwrap();
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        *slot = Some(sink.clone());
    }
    let mut started = Some(started);
    let mut bad_packets = 0;
    let mut samples: Option<SampleBuffer<f32>> = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            sink.stop();
            return Ok(());
        }
        while sink.len() > 8 {
            if cancel.load(Ordering::Relaxed) {
                sink.stop();
                return Ok(());
            }
            thread::sleep(Duration::from_millis(15));
        }
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => {
                bad_packets = 0;
                d
            }
            Err(Error::DecodeError(_)) => {
                bad_packets += 1;
                if bad_packets > 50 {
                    bail!("连续音频解码失败，请更换线路")
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count() as u16;
        let buffer =
            samples.get_or_insert_with(|| SampleBuffer::new(decoded.capacity() as u64, spec));
        if buffer.capacity() < decoded.frames() * channels as usize {
            *buffer = SampleBuffer::new(decoded.capacity() as u64, spec);
        }
        buffer.copy_interleaved_ref(decoded);
        sink.append(SamplesBuffer::new(
            channels,
            spec.rate,
            buffer.samples().to_vec(),
        ));
        if let Some(started) = started.take() {
            started()
        }
    }
    while !sink.empty() {
        if cancel.load(Ordering::Relaxed) {
            sink.stop();
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}
// Keep one processor after the queue and device-format conversion, so its
// history survives packet boundaries and preset changes affect queued audio.
struct EffectsOutput<S> {
    source: S,
    settings: Arc<PlaybackSettings>,
    cancel: Arc<AtomicBool>,
    dsp: Processor,
    channel: u16,
    right: f32,
    gain: f32,
}
impl<S: Source> EffectsOutput<S> {
    fn new(source: S, settings: Arc<PlaybackSettings>, cancel: Arc<AtomicBool>) -> Self {
        let dsp = Processor::for_output(
            source.sample_rate(),
            settings.effect.load(Ordering::Relaxed) as usize,
            settings.volume.load(Ordering::Relaxed) as u16,
            source.channels(),
        );
        Self {
            source,
            settings,
            cancel,
            dsp,
            channel: 0,
            right: 0.0,
            gain: 1.0,
        }
    }
}
impl<S: Source> Iterator for EffectsOutput<S> {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        let channels = self.source.channels();
        let sample = match self.channel {
            0 => {
                let left = self.source.next()?;
                let right = if channels > 1 {
                    self.source.next()?
                } else {
                    left
                };
                let volume = self.settings.volume.load(Ordering::Relaxed) as u16;
                self.gain = volume as f32 / 100.0;
                let effect = self.settings.effect.load(Ordering::Relaxed) as usize;
                self.dsp.set(effect, volume);
                let [left, right] = self.dsp.render(Some([left, right]));
                self.right = right;
                if channels == 1 {
                    (left + right) * 0.5
                } else {
                    left
                }
            }
            1 => self.right,
            _ => self.source.next()? * self.gain,
        };
        self.channel = (self.channel + 1) % channels;
        Some(if self.cancel.load(Ordering::Relaxed) {
            0.0
        } else {
            sample
        })
    }
}
impl<S: Source> Source for EffectsOutput<S> {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        self.source.channels()
    }
    fn sample_rate(&self) -> u32 {
        self.source.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}
struct Metered<S> {
    source: S,
    levels: Arc<Mutex<Levels>>,
    channels: u16,
    index: usize,
    peaks: [f32; 2],
    window: Vec<f32>,
}
impl<S: Source> Metered<S> {
    fn new(source: S, levels: Arc<Mutex<Levels>>) -> Self {
        let channels = source.channels();
        Self {
            source,
            levels,
            channels,
            index: 0,
            peaks: [0.; 2],
            window: Vec::with_capacity(1024),
        }
    }
}
impl<S: Source> Iterator for Metered<S> {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        let sample = self.source.next()?;
        let channel = self.index;
        self.peaks[channel.min(1)] = self.peaks[channel.min(1)].max(sample.abs());
        if channel == 0 {
            self.window.push(sample)
        }
        self.index = (channel + 1) % self.channels as usize;
        if self.index == 0 && self.window.len() >= 1024 {
            if let Ok(mut levels) = self.levels.try_lock() {
                levels.left = self.peaks[0];
                levels.right = if self.channels == 1 {
                    self.peaks[0]
                } else {
                    self.peaks[1]
                };
                levels.samples.clone_from(&self.window);
                levels.updated = std::time::Instant::now();
            }
            self.window.clear();
            self.peaks = [0.; 2];
        }
        Some(sample)
    }
}
impl<S: Source> Source for Metered<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.source.current_span_len()
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn sample_rate(&self) -> u32 {
        self.source.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.source.total_duration()
    }
}
use rustfft::{Fft, FftPlanner, num_complex::Complex32};

struct Spectrum {
    fft: Arc<dyn Fft<f32>>,
    buffer: Vec<Complex32>,
    scratch: Vec<Complex32>,
    window: [f32; 1024],
    bands: [(usize, usize); 24],
}
impl Spectrum {
    fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(1024);
        Self {
            scratch: vec![Complex32::default(); fft.get_inplace_scratch_len()],
            fft,
            buffer: vec![Complex32::default(); 1024],
            window: std::array::from_fn(|i| {
                0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 1023.).cos()
            }),
            bands: std::array::from_fn(|i| {
                let low = 512_f32.powf(i as f32 / 24.) as usize;
                let high = 512_f32.powf((i + 1) as f32 / 24.) as usize;
                (low, high.max(low + 1).min(512))
            }),
        }
    }
    fn analyze(&mut self, samples: &[f32]) -> Vec<u64> {
        for ((value, weight), sample) in self.buffer.iter_mut().zip(&self.window).zip(samples) {
            *value = Complex32::new(weight * sample, 0.);
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);
        self.bands
            .iter()
            .map(|&(low, high)| {
                let power = self.buffer[low..high]
                    .iter()
                    .map(|c| c.norm())
                    .fold(0_f32, f32::max)
                    / 256.;
                ((20. * power.max(0.00001).log10() + 60.) / 60. * 100.).clamp(0., 100.) as u64
            })
            .collect()
    }
}
pub fn spectrum(samples: &[f32]) -> Vec<u64> {
    if samples.len() < 1024 {
        return vec![0; 24];
    }
    thread_local! {static SPECTRUM: std::cell::RefCell<Spectrum> = std::cell::RefCell::new(Spectrum::new());}
    SPECTRUM.with_borrow_mut(|s| s.analyze(samples))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn meter_spans_short_packets() {
        for frames in [576, 960] {
            let (sink, source) = Sink::new();
            let levels = Arc::new(Mutex::new(Levels::default()));
            let metered =
                Metered::new(UniformSourceIterator::new(source, 2, 44100), levels.clone());
            for _ in 0..4 {
                sink.append(SamplesBuffer::new(2, 44100, vec![0.5; frames * 2]));
            }
            assert_eq!(metered.take(4096).count(), 4096);
            let result = levels.lock().unwrap();
            assert_eq!((result.left, result.right), (0.5, 0.5));
            assert_eq!(result.samples, vec![0.5; 1024]);
        }
    }
    #[test]
    fn meter_includes_last_right_sample() {
        let levels = Arc::new(Mutex::new(Levels::default()));
        let mut samples = vec![0.1; 2048];
        samples[2047] = 0.9;
        let source = SamplesBuffer::new(2, 44100, samples);
        assert_eq!(Metered::new(source, levels.clone()).count(), 2048);
        assert_eq!(levels.lock().unwrap().right, 0.9);
    }
    #[test]
    fn fft_sine_has_energy_silence_does_not() {
        assert!(spectrum(&vec![0.; 1024]).iter().all(|v| *v == 0));
        let s: Vec<_> = (0..1024)
            .map(|i| (std::f32::consts::TAU * 32. * i as f32 / 1024.).sin())
            .collect();
        let bins = spectrum(&s);
        let peak = bins.iter().enumerate().max_by_key(|(_, v)| *v).unwrap().0;
        assert!((11..16).contains(&peak));
        assert_eq!(spectrum(&[0.; 1024]), vec![0; 24]);
    }
    #[test]
    fn output_applies_a_preset_to_audio_already_queued() {
        let settings = Arc::new(PlaybackSettings {
            effect: AtomicU8::new(Effect::Original as u8),
            volume: AtomicU8::new(100),
        });
        let (sink, source) = Sink::new();
        // Match the initial format used by Rodio's empty queue.
        let source = UniformSourceIterator::new(source, 2, 44100);
        let mut output =
            EffectsOutput::new(source, settings.clone(), Arc::new(AtomicBool::new(false)));
        for _ in 0..4 {
            sink.append(SamplesBuffer::new(2, 44100, [0.25, -0.1].repeat(2048)));
        }
        let dry: Vec<_> = output.by_ref().take(4096).collect();
        assert_eq!(&dry[4094..], &[0.25, -0.1]);
        assert!(sink.len() > 1);

        settings
            .effect
            .store(Effect::Livehouse as u8, Ordering::Relaxed);
        let wet: Vec<_> = output.by_ref().take(4096).collect();
        assert_eq!(wet.len(), 4096);
        assert!(wet.iter().all(|sample| sample.is_finite()));
        assert!((wet[4094] - dry[4094]).abs() > 0.01);

        settings
            .effect
            .store(Effect::Original as u8, Ordering::Relaxed);
        assert_eq!(output.next(), Some(0.25));
        assert_eq!(output.next(), Some(-0.1));
    }
    #[test]
    fn errors_hide_credentials() {
        let text = redact_error(
            "failed socks5://user:secret@host:1 secret",
            "https://stream",
            "socks5://user:secret@host:1",
        );
        assert!(!text.contains("secret"));
    }
}
