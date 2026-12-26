//! The thread that reads the file and decodes it. `None` always means: this engine cannot play it.
#[cfg(not(windows))]
use super::plain::{self, Painter};
use super::*;

/// A decoded picture, before it is known whether it will be shown.
#[cfg(windows)]
type Taken = QueuedFrame;
#[cfg(not(windows))]
type Taken = (f64, AvFrame);

pub(super) fn run(
    shared: &Shared,
    api: &'static FfmpegApi,
    device: &Arc<SharedDevice>,
    ffmpeg: &FfmpegPaths,
    path: &Path,
) -> Option<()> {
    let format = open_input(api, path)?;
    let (info, meta) = probe::look_at(api, format.0)?;
    let video = Decoder::open(api, &format, meta.index, Some(device))?;
    let sounds: Vec<i32> = info
        .audio
        .iter()
        .filter_map(|t| t.stream.map(|i| i as i32))
        .collect();
    let usual = usual_audio(&info);
    #[cfg(not(windows))]
    let painter = {
        let shown = info.video.as_ref()?;
        Painter::new([shown.width, shown.height], &meta)?
    };
    {
        let mut st = shared.lock();
        let first = st.subtitles.len();
        st.subtitles.extend(info.subtitles.iter().cloned());
        if !st.is_subtitle_chosen {
            st.settings.subtitle = st.settings.subtitle.map(|index| index + first);
            st.has_new_subtitle = true;
        }
        st.info = Some(info);
        st.queue = video.queue;
        st.stage = Stage::Open;
    }
    shared.repaint();

    #[cfg(windows)]
    static GENERATION: AtomicU64 = AtomicU64::new(1);
    let mut worker = Worker {
        shared,
        api,
        format,
        meta,
        video,
        sounds,
        usual,
        sound: None,
        frame: AvFrame::alloc(api)?,
        #[cfg(windows)]
        device,
        #[cfg(windows)]
        pace: Pace::new(Arc::clone(device)),
        #[cfg(not(windows))]
        painter,
        #[cfg(windows)]
        generation: GENERATION.fetch_add(1, Ordering::Relaxed),
        seek_gen: 0,
        target: 0.0,
        back: 0.0,
        before: None,
        has_picture: false,
        is_first: true,
        is_untouched: true,
        is_filling: true,
        is_read: false,
        delay: 0.0,
        shift: 0.0,
    };
    loop {
        let (seek, subtitle, queued) = {
            let mut st = shared.lock();
            if st.closing {
                return Some(());
            }
            st.is_woken = false;
            let subtitle = std::mem::take(&mut st.has_new_subtitle);
            if subtitle && st.is_picture_subtitle() {
                let at = st.clock.at();
                hand_over(&mut st, at, false);
                drop(st);
                shared.repaint();
                return Some(());
            }
            let seek = st.pending_seek.take().map(|to| {
                worker.seek_gen = st.seek_gen;
                worker.delay = st.settings.audio_delay;
                (to, st.settings.audio)
            });
            (seek, subtitle, st.frames.len())
        };
        if subtitle {
            load_subtitle(shared, ffmpeg, path);
        }
        if let Some((to, track)) = seek {
            worker.choose_sound(track)?;
            worker.target = to;
            worker.back = 0.0;
            worker.jump(to);
        }
        if worker.work(queued)? {
            continue;
        }
        let st = shared.lock();
        if st.is_woken {
            continue;
        }
        // Everything is full. A new command or a shown picture ends the wait, while the sound
        // that was played makes room without a word.
        let is_heard = !st.settings.paused && worker.sound.as_ref().is_some_and(|s| !s.is_done());
        if is_heard {
            drop(shared.work.wait_timeout(st, SOUND_CHECK));
        } else {
            drop(shared.work.wait(st));
        }
    }
}

/// How often to look whether there is room for more sound. That is much less than what is kept.
const SOUND_CHECK: Duration = Duration::from_millis(150);

fn load_subtitle(shared: &Shared, ffmpeg: &FfmpegPaths, path: &Path) {
    let (track, at) = {
        let st = shared.lock();
        let track = st.settings.subtitle.and_then(|i| st.subtitles.get(i));
        (track.cloned(), st.clock.at())
    };
    let source = track.and_then(|t| t.file.map(Source::File).or(t.stream.map(Source::Stream)));
    let subs = source.map(|source| {
        let repaint = Arc::clone(&shared.repaint);
        Arc::new(SubTrack::load(&ffmpeg.ffmpeg, path, source, at, repaint))
    });
    shared.lock().subs = subs;
}

fn next_id() -> u64 {
    static ID: AtomicU64 = AtomicU64::new(1);
    ID.fetch_add(1, Ordering::Relaxed)
}

/// The third one makes a jump a quarter faster. More only take memory: each one holds several
/// pictures.
#[cfg(not(windows))]
fn threads() -> c_int {
    let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
    if cores > 2 { 3 } else { 2 }
}
/// How many pictures the decoder for AV1 works on at once. A second one takes 30 MB.
#[cfg(not(windows))]
const AV1_DELAY: &CStr = c"1";

pub(super) enum Next {
    /// It is in the frame that was passed in.
    Frame,
    /// Nothing more until the next packet is read.
    Hungry,
    End,
}

/// One stream on its way through its decoder.
pub(super) struct Decoder {
    pub(super) context: AvCodecCtx,
    stream: i32,
    time_base: AVRational,
    packets: VecDeque<AvPacket>,
    bytes: usize,
    /// When the last packet was due, in seconds.
    last: Option<f64>,
    /// Failures in a row.
    errors: u32,
    is_done: bool,
    pub(super) queue: Queue,
    /// A jump goes there. Pictures on the way are left out when no other one needs them.
    pub(super) hurry_to: Option<i64>,
}

impl Decoder {
    /// Decodes on the graphics card, or else as well as the processor can, when there is a
    /// `device`: the stream is a video.
    pub(super) fn open(
        api: &FfmpegApi,
        format: &AvFormat,
        stream: i32,
        device: Option<&Arc<SharedDevice>>,
    ) -> Option<Self> {
        let mut options = AvDict::new();
        unsafe {
            let st = ffi::fmt_stream(format.0, stream as u32);
            let par = ffi::stream_codecpar(st);
            let time_base = ffi::stream_time_base(st);
            let queue = Queue::for_size([ffi::par_width(par), ffi::par_height(par)]);
            let decoder = probe::decoder_for(api, ffi::par_codec_id(par));
            if decoder.is_null() {
                return None;
            }
            let context = AvCodecCtx((api.avcodec_alloc_context3)(decoder));
            if context.0.is_null() || (api.avcodec_parameters_to_context)(context.0, par) < 0 {
                return None;
            }
            ffi::cc_set_pkt_timebase(context.0, time_base);
            #[cfg(not(windows))]
            if device.is_some() {
                let is_av1 = ffi::par_codec_id(par) == ffi::AV_CODEC_ID_AV1;
                ffi::cc_set_thread_count(context.0, threads());
                if is_av1 {
                    options.set(api, c"max_frame_delay", AV1_DELAY);
                }
            }
            #[cfg(windows)]
            if let Some(device) = device {
                ffi::cc_set_thread_count(context.0, 1);
                ffi::cc_set_get_format(context.0, Some(pick_d3d11_format));
                // The decoder owns it from here on.
                ffi::cc_set_hw_device_ctx(context.0, device.make_ffmpeg_hw_device(api)?);
                let extra = CString::new((queue.most + EXTRA_SURFACES).to_string()).ok()?;
                options.set(api, c"extra_hw_frames", &extra);
            }
            if (api.avcodec_open2)(context.0, decoder, options.as_mut_ptr()) < 0 {
                return None;
            }
            Some(Self {
                context,
                stream,
                time_base,
                packets: VecDeque::new(),
                bytes: 0,
                last: None,
                errors: 0,
                is_done: false,
                queue,
                hurry_to: None,
            })
        }
    }

    fn start_over(&mut self, api: &FfmpegApi) {
        unsafe { (api.avcodec_flush_buffers)(self.context.0) };
        self.packets.clear();
        self.bytes = 0;
        self.last = None;
        self.errors = 0;
        self.is_done = false;
    }

    pub(super) fn push(&mut self, packet: AvPacket) {
        self.bytes += packet.size();
        self.packets.push_back(packet);
    }

    /// `is_read` says that no more packets will come. What is damaged is left out.
    pub(super) fn next(&mut self, api: &FfmpegApi, frame: &mut AvFrame, is_read: bool) -> Next {
        while !self.is_done && self.errors < MAX_ERRORS {
            let got = unsafe { (api.avcodec_receive_frame)(self.context.0, frame.as_mut_ptr()) };
            let sent = match got {
                0 => {
                    self.errors = 0;
                    return Next::Frame;
                }
                ffi::AVERROR_EOF => break,
                ffi::AVERROR_EAGAIN => {
                    let packet = self.packets.pop_front();
                    if packet.is_none() && !is_read {
                        return Next::Hungry;
                    }
                    self.leave_out(packet.as_ref());
                    self.bytes -= packet.as_ref().map_or(0, AvPacket::size);
                    let packet = packet.as_ref().map_or(null(), AvPacket::as_ptr);
                    unsafe { (api.avcodec_send_packet)(self.context.0, packet) }
                }
                error => error,
            };
            self.errors += u32::from(sent < 0);
        }
        self.is_done = true;
        Next::End
    }

    /// Lets the decoder skip `packet` when it is on the way of a jump, another one that comes
    /// later is still early enough, and nothing needs its picture.
    fn leave_out(&mut self, packet: Option<&AvPacket>) {
        let Some(to) = self.hurry_to else { return };
        let on_the_way = |time: i64| time != ffi::AV_NOPTS_VALUE && time <= to;
        let is_covered = packet.is_some_and(|packet| {
            let later = |other: &AvPacket| other.shown_at() > packet.shown_at();
            on_the_way(packet.shown_at())
                && (self.packets.iter()).any(|other| later(other) && on_the_way(other.shown_at()))
        });
        let which = if is_covered {
            ffi::AVDISCARD_NONREF
        } else {
            ffi::AVDISCARD_DEFAULT
        };
        unsafe { ffi::cc_set_skip_frame(self.context.0, which) };
    }
}

struct Sound {
    /// Which one of `Info::audio`.
    track: usize,
    decoder: Decoder,
    resampler: Option<Resampler>,
    feed: Option<Feed>,
}

impl Sound {
    fn is_done(&self) -> bool {
        self.decoder.is_done
    }

    fn wants_more(&self) -> bool {
        !self.is_done() && !self.feed.as_ref().is_some_and(Feed::is_full)
    }
}

struct Worker<'a> {
    shared: &'a Shared,
    api: &'static FfmpegApi,
    #[cfg(windows)]
    device: &'a Arc<SharedDevice>,
    format: AvFormat,
    meta: StreamMeta,
    video: Decoder,
    /// The streams of `Info::audio`, and which one plays when none was chosen.
    sounds: Vec<i32>,
    usual: usize,
    sound: Option<Sound>,
    frame: AvFrame,
    #[cfg(windows)]
    pace: Pace,
    #[cfg(windows)]
    generation: u64,
    #[cfg(not(windows))]
    painter: Painter,
    /// The jump that everything here belongs to.
    seek_gen: u64,
    /// Where that jump goes, and how much further back reading had to start for it.
    target: f64,
    back: f64,
    /// The last picture before `target`. It is the right one when the next one comes later.
    before: Option<Taken>,
    /// The graphics card, or the processor in its place, does decode this file.
    has_picture: bool,
    /// No picture has been handed over since the jump.
    is_first: bool,
    /// Nothing has been read yet.
    is_untouched: bool,
    /// More pictures are decoded, until there are enough of them.
    is_filling: bool,
    /// The end of the file was reached.
    is_read: bool,
    delay: f64,
    /// Added to the time of every packet, for files with more than one recording.
    shift: f64,
}

impl Worker<'_> {
    fn choose_sound(&mut self, track: Option<usize>) -> Option<()> {
        let track = track
            .filter(|i| *i < self.sounds.len())
            .unwrap_or(self.usual);
        let Some(&stream) = self.sounds.get(track) else {
            return Some(());
        };
        if self.sound.as_ref().is_none_or(|s| s.track != track) {
            self.sound = Some(Sound {
                track,
                decoder: Decoder::open(self.api, &self.format, stream, None)?,
                resampler: None,
                feed: None,
            });
        }
        Some(())
    }

    /// Starts to read at the last whole picture before `to`.
    fn jump(&mut self, to: f64) {
        if !self.is_untouched || to > 0.05 {
            let at = ((to + self.meta.start_secs) * ffi::AV_TIME_BASE as f64) as i64;
            unsafe { (self.api.av_seek_frame)(self.format.0, -1, at, ffi::AVSEEK_FLAG_BACKWARD) };
        }
        self.video.start_over(self.api);
        if let Some(sound) = &mut self.sound {
            sound.decoder.start_over(self.api);
            sound.resampler = None;
            sound.feed = None;
        }
        self.before = None;
        self.is_first = true;
        self.is_read = false;
        self.shift = 0.0;
        let tick = (self.video.time_base.as_f64()).filter(|_| !self.meta.can_jump);
        let place = self.target + self.meta.start_secs;
        self.video.hurry_to = tick.map(|tick| (place / tick) as i64);
        self.change(|st| {
            st.audio = None;
            st.video_eof = false;
        });
        if self.sound.is_none() {
            self.change(|st| st.audio_eof = true);
        }
    }

    /// Changes what the interface sees, unless it has jumped somewhere else in the meantime.
    fn change(&self, change: impl FnOnce(&mut SharedState)) {
        let mut st = self.shared.lock();
        if st.seek_gen == self.seek_gen {
            change(&mut st);
        }
    }

    /// One small piece of work, so that commands never wait. Returns false when everything is
    /// full. `queued` pictures wait to be shown.
    fn work(&mut self, queued: usize) -> Option<bool> {
        // A few at a time: the graphics card and this thread can rest longer in between.
        if queued <= self.video.queue.low {
            self.is_filling = true;
        } else if queued >= self.video.queue.most {
            self.is_filling = false;
        }
        let wants_picture = self.is_filling && !self.video.is_done;
        let wants_sound = self.sound.as_ref().is_some_and(Sound::wants_more);
        if !self.is_read {
            // One stream can be far ahead of the other in the file, but not endlessly.
            let sound = self.sound.as_ref().map_or(0, |s| s.decoder.packets.len());
            let has_video_room =
                self.video.packets.len() < MAX_VIDEO_PKTS && self.video.bytes < MAX_VIDEO_BYTES;
            // Looking further ahead shows what a jump can leave out.
            let ahead = if self.is_first { 16 } else { 4 };
            if (wants_picture && self.video.packets.len() < ahead && sound < MAX_AUDIO_PKTS)
                || (wants_sound && sound < 8 && has_video_room)
            {
                self.read();
                return Some(true);
            }
        }
        // The sound first: its device takes longer to start.
        let mut is_busy = wants_sound && self.decode_sound()?;
        is_busy |= wants_picture && self.decode_video()?;
        if !is_busy && wants_sound {
            // There is none for a long time. The pictures go on in silence.
            self.feed().add_silence();
            is_busy = true;
        }
        Some(is_busy)
    }

    fn read(&mut self) {
        self.is_untouched = false;
        let packet = AvPacket::alloc(self.api).filter(|packet| {
            (unsafe { (self.api.av_read_frame)(self.format.0, packet.as_mut_ptr()) }) >= 0
        });
        let Some(packet) = packet else {
            self.is_read = true;
            return;
        };
        let stream = packet.stream_index();
        let sound = self.sound.as_mut().map(|s| &mut s.decoder);
        let decoders = [Some(&mut self.video), sound].into_iter().flatten();
        let Some(decoder) = decoders.into_iter().find(|d| d.stream == stream) else {
            return;
        };
        if self.meta.can_jump
            && let Some(due) = decoder.time_base.secs(packet.due())
        {
            // Another recording has its own time. It goes on where the one before it ended.
            if let Some(last) = decoder.last
                && !(last - JUMP_BACK..last + JUMP_AHEAD).contains(&(due + self.shift))
            {
                self.shift = last - due;
            }
            decoder.last = Some(due + self.shift);
            if let Some(tick) = decoder.time_base.as_f64() {
                packet.move_by((self.shift / tick) as i64);
            }
        }
        decoder.push(packet);
    }

    /// The way to the sound device, which opens with the first sound after a jump.
    fn feed(&mut self) -> &mut Feed {
        let (shared, target, seek_gen) = (self.shared, self.target, self.seek_gen);
        let sound = self.sound.as_mut().expect("only called with sound");
        sound.feed.get_or_insert_with(|| {
            let audio = Arc::new(NativeAudio::open(target, Arc::clone(&shared.loudness)));
            let mut st = shared.lock();
            audio.out.set_paused(st.settings.paused);
            if st.seek_gen == seek_gen {
                if st.running {
                    audio.start_once();
                }
                st.audio = Some(Arc::clone(&audio));
            }
            Feed::new(audio)
        })
    }

    /// Returns whether anything was done.
    fn decode_sound(&mut self) -> Option<bool> {
        // A packet does not have to give any sound.
        let mut is_busy = (self.sound.as_ref()).is_some_and(|s| !s.decoder.packets.is_empty());
        while let Some(sound) = &mut self.sound
            && sound.wants_more()
        {
            if sound.feed.as_mut().is_some_and(Feed::close_gap) {
                is_busy = true;
                continue;
            }
            match sound.decoder.next(self.api, &mut self.frame, self.is_read) {
                Next::Frame => is_busy = true,
                Next::Hungry => break,
                Next::End => {
                    if let Some(feed) = &sound.feed {
                        feed.finish();
                    }
                    self.change(|st| st.audio_eof = true);
                    return Some(true);
                }
            }
            let frame = &self.frame;
            let at = sound.decoder.time_base.secs(frame.best_pts());
            let at = at.map(|at| at - self.meta.start_secs + self.delay);
            let rate = f64::from(frame.sample_rate().max(1));
            let length = f64::from(frame.nb_samples()) / rate;
            if at.is_some_and(|at| at + length <= self.target) {
                continue;
            }
            let context = sound.decoder.context.0;
            if !(sound.resampler.as_ref()).is_some_and(|r| r.matches(frame, context)) {
                sound.resampler = Resampler::new(self.api, frame, context);
                if sound.resampler.is_none() && sound.feed.is_none() {
                    return None;
                }
            }
            // Lent out, so that the way to the device can be opened with it at hand.
            let mut resampler = sound.resampler.take();
            let pcm = (resampler.as_mut()).and_then(|r| r.convert(self.api, &self.frame));
            if let Some(pcm) = pcm {
                self.feed().add(at, pcm);
            }
            if let Some(sound) = &mut self.sound {
                sound.resampler = resampler;
            }
        }
        Some(is_busy)
    }

    /// Decodes up to the next picture that is needed. Returns whether anything was done.
    fn decode_video(&mut self) -> Option<bool> {
        // Not every packet gives a picture.
        let is_busy = !self.video.packets.is_empty();
        // Pictures before the target are only decoded because the next ones need them.
        for done in 0..64 {
            match self.video.next(self.api, &mut self.frame, self.is_read) {
                Next::Frame => {}
                Next::Hungry if self.has_picture || self.video.errors == 0 => {
                    return Some(is_busy || done > 0);
                }
                Next::Hungry => return None,
                Next::End => {
                    let has_none = self.is_first && self.before.is_none();
                    if has_none && self.go_further_back() {
                        return Some(true);
                    }
                    if !self.has_picture {
                        return None;
                    }
                    let last = self.before.take().filter(|_| self.is_first);
                    let last = last.and_then(|last| self.ready(last));
                    self.change(|st| {
                        st.frames.extend(last);
                        st.video_eof = true;
                    });
                    self.shared.repaint();
                    return Some(true);
                }
            }
            #[cfg(windows)]
            let is_known = self.frame.format() == ffi::AV_PIX_FMT_D3D11;
            #[cfg(not(windows))]
            let is_known = plain::is_known(self.frame.format());
            if !is_known {
                if !self.has_picture {
                    return None;
                }
                continue;
            }
            self.has_picture = true;
            let time = self.video.time_base.secs(self.frame.best_pts());
            let time = time.map_or(self.target, |t| (t - self.meta.start_secs).max(0.0));
            let picture = self.take_picture(time)?;
            let is_on_the_way = time < self.target - SAME;
            #[cfg(windows)]
            self.pace.keep(&picture.picture, is_on_the_way);
            if is_on_the_way {
                self.before = Some(picture);
                continue;
            }
            if std::mem::take(&mut self.is_first) && time > self.target + SAME {
                let before = self.before.take();
                if before.is_none() && self.go_further_back() {
                    return Some(true);
                }
                let before = before.and_then(|before| self.ready(before));
                self.hand_over_pictures(before);
            }
            self.video.hurry_to = None;
            unsafe { ffi::cc_set_skip_frame(self.video.context.0, ffi::AVDISCARD_DEFAULT) };
            let picture = self.ready(picture)?;
            self.hand_over_pictures(Some(picture));
            return Some(true);
        }
        Some(true)
    }

    /// Some files do not say where whole pictures are, so reading may start behind the last one
    /// before the target. Returns false when it cannot start any earlier.
    fn go_further_back(&mut self) -> bool {
        if self.back >= self.target || self.back > 60.0 {
            return false;
        }
        self.back = (self.back * 3.0).max(2.0);
        self.jump((self.target - self.back).max(0.0));
        true
    }

    #[cfg(not(windows))]
    fn take_picture(&mut self, time: f64) -> Option<Taken> {
        let next = AvFrame::alloc(self.api)?;
        Some((time, std::mem::replace(&mut self.frame, next)))
    }

    /// Makes it as large as it is on the screen.
    #[cfg(not(windows))]
    fn ready(&mut self, (time, frame): Taken) -> Option<QueuedFrame> {
        let room = self.shared.lock().settings.size;
        let picture = self.painter.paint(&frame, &self.meta, room)?;
        Some(QueuedFrame {
            time,
            id: next_id(),
            picture: Arc::new(picture),
        })
    }

    #[cfg(windows)]
    fn ready(&mut self, picture: Taken) -> Option<QueuedFrame> {
        Some(picture)
    }

    #[cfg(windows)]
    fn take_picture(&mut self, time: f64) -> Option<Taken> {
        let frame = std::mem::replace(&mut self.frame, AvFrame::alloc(self.api)?);
        let id = next_id();
        let picture = Arc::new(GpuFrame {
            width: frame.width().min(self.meta.width).max(1),
            height: frame.height().min(self.meta.height).max(1),
            frame,
            id,
            generation: self.generation,
            color: self.meta.color,
            device: Arc::clone(self.device),
        });
        Some(QueuedFrame { time, id, picture })
    }

    fn hand_over_pictures(&self, picture: Option<QueuedFrame>) {
        let mut is_awaited = false;
        self.change(|st| {
            st.frames.extend(picture);
            is_awaited = !st.running;
        });
        if is_awaited {
            self.shared.repaint();
        }
    }
}
