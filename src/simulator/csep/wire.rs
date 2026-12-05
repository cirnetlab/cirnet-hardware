use super::{
    AnalogJob, Analysis, ChannelJob, ChannelRow, ModelCompletion, ModelEvent, ModelJob, ModelRow,
    NativeStatus, Observation, ObservationKind, Sample, SimError,
};
use std::io::{self, Read, Write};

pub(super) const ANALOG: u32 = 1;
pub(super) const DIGITAL: u32 = 2;
pub(super) const MIXED: u32 = 4;
pub(super) const NUMERICAL: u32 = 8;
pub(super) const SWEEP: u32 = 16;
pub(super) const CHANNELS: u32 = 32;
const CAPABILITIES: u32 = 0x3f;
const HEADER_BYTES: usize = 32;
const MAX_PAYLOAD: usize = 1024 * 1024;
pub(super) const MAX_DECK: usize = 64 * 1024;
pub(super) const MAX_SAMPLES: u32 = 100_000;
const MAX_EVENTS: u32 = 100_000;
const MAX_CHANNELS: usize = 16;
const MAX_PLACEMENTS: usize = 16;
const CIDER_SLOT: u8 = 8;
const CHUNK_LIMIT: u32 = 64;
const MAX_DIAGNOSTIC: usize = 1024;
const VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Kind {
    Hello = 1,
    Ack = 2,
    Job = 3,
    Cancel = 4,
    Chunk = 5,
    Terminal = 6,
    ChannelJob = 8,
    ChannelChunk = 9,
    ModelJob = 10,
    EventChunk = 11,
    ModelTerminal = 12,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Frame {
    pub(super) kind: Kind,
    pub(super) run_id: u64,
    pub(super) generation: u64,
    pub(super) sequence: u32,
    pub(super) payload: Vec<u8>,
}

impl Frame {
    pub(super) fn hello_for(capabilities: u32) -> Self {
        Self {
            kind: Kind::Hello,
            run_id: 0,
            generation: 0,
            sequence: 0,
            payload: capabilities.to_le_bytes().to_vec(),
        }
    }

    pub(super) fn ack_for(&self, required: u32) -> Result<(), SimError> {
        if self.kind != Kind::Ack
            || self.run_id != 0
            || self.generation != 0
            || self.sequence != 0
            || required == 0
            || required & !CAPABILITIES != 0
        {
            return Err(SimError::ProtocolMismatch);
        }
        let selected = self
            .payload
            .as_slice()
            .try_into()
            .map(u32::from_le_bytes)
            .map_err(|_| SimError::ProtocolMismatch)?;
        if selected == required {
            Ok(())
        } else if selected & !required != 0 {
            Err(SimError::ProtocolMismatch)
        } else if required & MIXED != 0 {
            Err(SimError::MixedSignalUnavailable)
        } else if required == ANALOG {
            Err(SimError::AnalogUnavailable)
        } else {
            Err(SimError::BackendUnavailable)
        }
    }

    pub(super) fn job(job: &AnalogJob<'_>) -> Result<Self, SimError> {
        if job.run_id == 0
            || job.generation == 0
            || job.deck.is_empty()
            || job.deck.len() > MAX_DECK
            || !job.deck.is_ascii()
            || job.deck.as_bytes().contains(&0)
            || !(1..=63).contains(&job.node.len())
            || !job
                .node
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            || !(1..=MAX_SAMPLES).contains(&job.sample_limit)
        {
            return Err(SimError::Unexecutable);
        }
        let (analysis, step, stop) = match job.analysis {
            Analysis::OperatingPoint => (1_u32, 0.0, 0.0),
            Analysis::Transient { step, stop }
                if step.is_finite() && stop.is_finite() && step > 0.0 && stop >= step =>
            {
                (2_u32, step, stop)
            }
            _ => return Err(SimError::Unexecutable),
        };
        let mut payload = Vec::with_capacity(32 + job.deck.len() + job.node.len());
        payload.extend((job.deck.len() as u32).to_le_bytes());
        payload.extend((job.node.len() as u32).to_le_bytes());
        payload.extend(job.sample_limit.to_le_bytes());
        payload.extend(analysis.to_le_bytes());
        payload.extend(step.to_le_bytes());
        payload.extend(stop.to_le_bytes());
        payload.extend(job.deck.as_bytes());
        payload.extend(job.node.as_bytes());
        Ok(Self {
            kind: Kind::Job,
            run_id: job.run_id,
            generation: job.generation,
            sequence: 0,
            payload,
        })
    }

    pub(super) fn channel_job(job: &ChannelJob<'_>) -> Result<(Self, Option<u32>), SimError> {
        if job.run_id == 0
            || job.generation == 0
            || job.deck.is_empty()
            || job.deck.len() > MAX_DECK
            || !job.deck.is_ascii()
            || job.deck.as_bytes().contains(&0)
            || !(1..=MAX_SAMPLES).contains(&job.sample_limit)
            || !(1..=MAX_CHANNELS).contains(&job.channels.len())
        {
            return Err(SimError::Unexecutable);
        }
        let source = job.source.unwrap_or_default();
        let valid_sweep = |start: f64, stop: f64| {
            start.is_finite()
                && stop.is_finite()
                && start < stop
                && start.abs() <= 1e15
                && stop.abs() <= 1e15
        };
        let (analysis, step, start, stop, ac_points, expected) = match job.analysis {
            Analysis::OperatingPoint if source.is_empty() => (1_u32, 0.0, 0.0, 0.0, 0, Some(1)),
            Analysis::Transient { step, stop }
                if source.is_empty()
                    && step.is_finite()
                    && stop.is_finite()
                    && step > 0.0
                    && stop >= step =>
            {
                (2, step, 0.0, stop, 0, None)
            }
            Analysis::DcSweep { start, stop, step }
                if valid_sweep(start, stop)
                    && step.is_finite()
                    && step > 0.0
                    && start + step > start
                    && (2..=63).contains(&source.len())
                    && source.starts_with(['V', 'v', 'I', 'i'])
                    && identifier(source) =>
            {
                let intervals = (stop - start) / step;
                if intervals >= f64::from(MAX_SAMPLES) {
                    return Err(SimError::CaptureLimit);
                }
                let whole = intervals.round();
                if whole < 1.0 || (whole - intervals).abs() > 1e-9 {
                    return Err(SimError::Unexecutable);
                }
                (3, step, start, stop, 0, Some(whole as u32 + 1))
            }
            Analysis::LinearAc {
                start,
                stop,
                points,
            } if valid_sweep(start, stop) && start > 0.0 && source.is_empty() && points >= 2 => {
                (4, 0.0, start, stop, points, Some(points))
            }
            _ => return Err(SimError::Unexecutable),
        };
        if expected.is_some_and(|count| count > job.sample_limit) {
            return Err(SimError::CaptureLimit);
        }
        let mut payload = Vec::with_capacity(48 + job.deck.len() + source.len());
        payload.extend((job.deck.len() as u32).to_le_bytes());
        payload.extend((job.channels.len() as u32).to_le_bytes());
        payload.extend(job.sample_limit.to_le_bytes());
        payload.extend(analysis.to_le_bytes());
        payload.extend(step.to_le_bytes());
        payload.extend(stop.to_le_bytes());
        payload.extend(start.to_le_bytes());
        payload.extend((source.len() as u32).to_le_bytes());
        payload.extend(ac_points.to_le_bytes());
        payload.extend(job.deck.as_bytes());
        payload.extend(source.as_bytes());
        observations(&mut payload, job.channels)?;
        Ok((
            Self {
                kind: Kind::ChannelJob,
                run_id: job.run_id,
                generation: job.generation,
                sequence: 0,
                payload,
            },
            expected,
        ))
    }

    pub(super) fn model_job(job: &ModelJob<'_>) -> Result<Self, SimError> {
        if job.run_id == 0
            || job.generation == 0
            || job.deck.len() > MAX_DECK
            || !job
                .deck
                .bytes()
                .all(|byte| matches!(byte, b' '..=b'~' | b'\r' | b'\n' | b'\t'))
            || job
                .deck
                .lines()
                .any(|line| line.trim_start().starts_with(['X', 'x']))
            || !(1..=MAX_SAMPLES).contains(&job.sample_limit)
            || job.event_limit > MAX_EVENTS
            || job.channels.len() > MAX_CHANNELS
            || job.event_names.len() > MAX_CHANNELS
            || !(1..=MAX_PLACEMENTS).contains(&job.placements.len())
        {
            return Err(SimError::Unexecutable);
        }
        let (profile, step, stop) = match job.analysis {
            Analysis::OperatingPoint
                if !job.channels.is_empty()
                    && job.event_names.is_empty()
                    && job.event_limit == 0 =>
            {
                (1, 0.0, 0.0)
            }
            Analysis::Transient { step, stop }
                if !job.event_names.is_empty()
                    && job.event_limit != 0
                    && step.is_finite()
                    && stop.is_finite()
                    && step >= 1e-15
                    && stop >= step
                    && stop <= 10.0 =>
            {
                (0, step, stop)
            }
            _ => return Err(SimError::Unexecutable),
        };
        let mut payload = Vec::with_capacity(32 + job.deck.len());
        payload.extend((job.deck.len() as u32).to_le_bytes());
        payload.extend(job.sample_limit.to_le_bytes());
        payload.extend(job.event_limit.to_le_bytes());
        payload.extend([
            job.channels.len() as u8,
            job.event_names.len() as u8,
            job.placements.len() as u8,
            profile,
        ]);
        payload.extend(step.to_le_bytes());
        payload.extend(stop.to_le_bytes());
        payload.extend(job.deck.as_bytes());
        observations(&mut payload, job.channels)?;
        for (index, name) in job.event_names.iter().enumerate() {
            if !(1..=127).contains(&name.len())
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.:".contains(&byte))
                || job.event_names[..index]
                    .iter()
                    .any(|other| name.eq_ignore_ascii_case(other))
            {
                return Err(SimError::Unexecutable);
            }
            payload.push(name.len() as u8);
            payload.extend(name.as_bytes());
        }
        for placement in job.placements {
            if !(1..=MAX_PLACEMENTS as u8).contains(&placement.model)
                || !(1..=MAX_CHANNELS).contains(&placement.nodes.len())
                || (placement.model == CIDER_SLOT) != (profile == 1)
            {
                return Err(SimError::Unexecutable);
            }
            payload.extend([placement.model, placement.nodes.len() as u8]);
            for node in placement.nodes {
                payload.extend(node.to_le_bytes());
            }
        }
        Ok(Self {
            kind: Kind::ModelJob,
            run_id: job.run_id,
            generation: job.generation,
            sequence: 0,
            payload,
        })
    }

    pub(super) fn cancel_ids(run_id: u64, generation: u64) -> Self {
        Self {
            kind: Kind::Cancel,
            run_id,
            generation,
            sequence: 1,
            payload: Vec::new(),
        }
    }

    pub(super) fn write_to(&self, pipe: &mut impl Write) -> io::Result<()> {
        if self.payload.len() > MAX_PAYLOAD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut header = [0; HEADER_BYTES];
        header[..4].copy_from_slice(b"CSEP");
        header[4..6].copy_from_slice(&VERSION.to_le_bytes());
        header[6] = self.kind as u8;
        header[8..16].copy_from_slice(&self.run_id.to_le_bytes());
        header[16..24].copy_from_slice(&self.generation.to_le_bytes());
        header[24..28].copy_from_slice(&self.sequence.to_le_bytes());
        header[28..32].copy_from_slice(&(self.payload.len() as u32).to_le_bytes());
        pipe.write_all(&header)?;
        pipe.write_all(&self.payload)?;
        pipe.flush()
    }

    pub(super) fn read_from(pipe: &mut impl Read) -> Result<Option<Self>, SimError> {
        let mut header = [0; HEADER_BYTES];
        if pipe
            .read(&mut header[..1])
            .map_err(|_| SimError::DriverError)?
            == 0
        {
            return Ok(None);
        }
        pipe.read_exact(&mut header[1..])
            .map_err(|_| SimError::ProtocolMismatch)?;
        if &header[..4] != b"CSEP"
            || u16::from_le_bytes(header[4..6].try_into().unwrap()) != VERSION
            || header[7] != 0
        {
            return Err(SimError::ProtocolMismatch);
        }
        let kind = match header[6] {
            1 => Kind::Hello,
            2 => Kind::Ack,
            3 => Kind::Job,
            4 => Kind::Cancel,
            5 => Kind::Chunk,
            6 => Kind::Terminal,
            8 => Kind::ChannelJob,
            9 => Kind::ChannelChunk,
            10 => Kind::ModelJob,
            11 => Kind::EventChunk,
            12 => Kind::ModelTerminal,
            _ => return Err(SimError::ProtocolMismatch),
        };
        let size = u32::from_le_bytes(header[28..32].try_into().unwrap()) as usize;
        if size > MAX_PAYLOAD {
            return Err(SimError::ProtocolMismatch);
        }
        let mut payload = vec![0; size];
        pipe.read_exact(&mut payload)
            .map_err(|_| SimError::ProtocolMismatch)?;
        Ok(Some(Self {
            kind,
            run_id: u64::from_le_bytes(header[8..16].try_into().unwrap()),
            generation: u64::from_le_bytes(header[16..24].try_into().unwrap()),
            sequence: u32::from_le_bytes(header[24..28].try_into().unwrap()),
            payload,
        }))
    }
}

fn identifier(name: &str) -> bool {
    name.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn observations(payload: &mut Vec<u8>, channels: &[Observation<'_>]) -> Result<(), SimError> {
    for (index, channel) in channels.iter().enumerate() {
        let name = channel.name;
        if !(1..=63).contains(&name.len())
            || !identifier(name)
            || matches!(channel.kind, ObservationKind::BranchCurrent)
                && (name.len() < 2 || !name.starts_with(['V', 'v', 'L', 'l']))
            || channels[..index].iter().any(|other| {
                other.kind as u8 == channel.kind as u8 && name.eq_ignore_ascii_case(other.name)
            })
        {
            return Err(SimError::Unexecutable);
        }
        payload.extend([channel.kind as u8, name.len() as u8]);
        payload.extend(name.as_bytes());
    }
    Ok(())
}

pub(super) enum ChannelUpdate {
    Rows(Vec<ChannelRow>),
    Terminal(u32, Option<(NativeStatus, String)>),
}

pub(super) struct ChannelStream<'a> {
    job: &'a ChannelJob<'a>,
    expected: Option<u32>,
    count: u32,
    next: u32,
    latest: Option<f64>,
}

impl<'a> ChannelStream<'a> {
    pub(super) fn new(job: &'a ChannelJob<'a>, expected: Option<u32>) -> Self {
        Self {
            job,
            expected,
            count: 0,
            next: 0,
            latest: None,
        }
    }

    pub(super) fn receive(&mut self, frame: Frame) -> Result<ChannelUpdate, SimError> {
        if frame.run_id != self.job.run_id
            || frame.generation != self.job.generation
            || frame.sequence != self.next
        {
            return Err(SimError::ProtocolMismatch);
        }
        match frame.kind {
            Kind::ChannelChunk => self.rows(&frame.payload),
            Kind::Terminal => self.terminal(&frame.payload),
            _ => Err(SimError::ProtocolMismatch),
        }
    }

    fn rows(&mut self, payload: &[u8]) -> Result<ChannelUpdate, SimError> {
        let ceiling = self.expected.unwrap_or(self.job.sample_limit);
        let width = 8 + 16 * self.job.channels.len();
        let (count, records) = chunk_records(payload, width, ceiling - self.count)?;
        let mut rows = Vec::with_capacity(count as usize);
        for record in records.chunks_exact(width) {
            let axis = f64::from_le_bytes(record[..8].try_into().unwrap());
            let valid_axis = match self.job.analysis {
                Analysis::OperatingPoint => axis == 0.0,
                Analysis::Transient { stop, .. } => {
                    axis >= 0.0 && axis <= stop + time_tolerance(stop)
                }
                Analysis::DcSweep { start, stop, .. } | Analysis::LinearAc { start, stop, .. } => {
                    let tolerance = time_tolerance(start.abs().max(stop.abs()));
                    axis >= start - tolerance
                        && axis <= stop + tolerance
                        && match self.latest {
                            Some(previous) => axis > previous,
                            None => (axis - start).abs() <= tolerance,
                        }
                }
            };
            if !axis.is_finite()
                || !valid_axis
                || self.latest.is_some_and(|previous| axis < previous)
            {
                return Err(SimError::ProtocolMismatch);
            }
            let values = channel_values(
                &record[8..],
                matches!(self.job.analysis, Analysis::LinearAc { .. }),
            )?;
            rows.push(ChannelRow { axis, values });
            self.latest = Some(axis);
        }
        self.count += count;
        self.next += 1;
        Ok(ChannelUpdate::Rows(rows))
    }

    fn terminal(&self, payload: &[u8]) -> Result<ChannelUpdate, SimError> {
        if !(8..=8 + MAX_DIAGNOSTIC).contains(&payload.len()) {
            return Err(SimError::ProtocolMismatch);
        }
        let status = i32::from_le_bytes(payload[..4].try_into().unwrap());
        let count = u32::from_le_bytes(payload[4..8].try_into().unwrap());
        let failure = terminal_failure(status, &payload[8..])?;
        if count != self.count {
            return Err(SimError::ProtocolMismatch);
        }
        if failure.is_none() {
            let stop = match self.job.analysis {
                Analysis::OperatingPoint => 0.0,
                Analysis::Transient { stop, .. }
                | Analysis::DcSweep { stop, .. }
                | Analysis::LinearAc { stop, .. } => stop,
            };
            if count == 0
                || self.expected.is_some_and(|expected| expected != count)
                || self
                    .latest
                    .is_none_or(|last| (last - stop).abs() > time_tolerance(stop.abs()))
            {
                return Err(SimError::ProtocolMismatch);
            }
        }
        Ok(ChannelUpdate::Terminal(count, failure))
    }
}

fn channel_values(records: &[u8], complex: bool) -> Result<Vec<(f64, f64)>, SimError> {
    records
        .as_chunks::<16>()
        .0
        .iter()
        .map(|value| {
            let real = f64::from_le_bytes(value[..8].try_into().unwrap());
            let imag = f64::from_le_bytes(value[8..].try_into().unwrap());
            if !real.is_finite() || !imag.is_finite() || (!complex && imag != 0.0) {
                return Err(SimError::ProtocolMismatch);
            }
            Ok((real, imag))
        })
        .collect()
}

pub(super) struct Stream<'a> {
    job: &'a AnalogJob<'a>,
    next: u32,
    count: u32,
    latest_time: Option<f64>,
}

pub(super) enum Update {
    Chunk(Vec<Sample>),
    Terminal(u32, Option<(NativeStatus, String)>),
}

impl<'a> Stream<'a> {
    pub(super) fn new(job: &'a AnalogJob<'a>) -> Self {
        Self {
            job,
            next: 0,
            count: 0,
            latest_time: None,
        }
    }

    pub(super) fn receive(&mut self, frame: Frame) -> Result<Update, SimError> {
        if frame.run_id != self.job.run_id
            || frame.generation != self.job.generation
            || frame.sequence != self.next
        {
            return Err(SimError::ProtocolMismatch);
        }
        match frame.kind {
            Kind::Chunk => self.chunk(&frame.payload),
            Kind::Terminal => self.terminal(&frame.payload),
            _ => Err(SimError::ProtocolMismatch),
        }
    }

    fn chunk(&mut self, payload: &[u8]) -> Result<Update, SimError> {
        let (count, records) = chunk_records(payload, 16, self.job.sample_limit - self.count)?;
        let mut samples = Vec::with_capacity(count as usize);
        let mut latest_time = self.latest_time;
        for record in records.as_chunks::<16>().0 {
            let sample = Sample {
                seconds: f64::from_le_bytes(record[..8].try_into().unwrap()),
                volts: f64::from_le_bytes(record[8..].try_into().unwrap()),
            };
            if !sample.seconds.is_finite()
                || !sample.volts.is_finite()
                || sample.seconds < 0.0
                || latest_time.is_some_and(|previous| previous > sample.seconds)
                || matches!(self.job.analysis, Analysis::OperatingPoint) && sample.seconds != 0.0
            {
                return Err(SimError::ProtocolMismatch);
            }
            latest_time = Some(sample.seconds);
            samples.push(sample);
        }
        self.latest_time = latest_time;
        self.count += count;
        self.next += 1;
        Ok(Update::Chunk(samples))
    }

    fn terminal(&self, payload: &[u8]) -> Result<Update, SimError> {
        if !(8..=8 + MAX_DIAGNOSTIC).contains(&payload.len()) {
            return Err(SimError::ProtocolMismatch);
        }
        let status = i32::from_le_bytes(payload[..4].try_into().unwrap());
        let count = u32::from_le_bytes(payload[4..8].try_into().unwrap());
        let failure = terminal_failure(status, &payload[8..])?;
        if count != self.count {
            return Err(SimError::ProtocolMismatch);
        }
        if failure.is_none() {
            if count == 0 || matches!(self.job.analysis, Analysis::OperatingPoint) && count != 1 {
                return Err(SimError::ProtocolMismatch);
            }
            if let Analysis::Transient { stop, .. } = self.job.analysis
                && self
                    .latest_time
                    .is_none_or(|time| (time - stop).abs() > stop * 1.0e-9)
            {
                return Err(SimError::ProtocolMismatch);
            }
        }
        Ok(Update::Terminal(count, failure))
    }
}

fn chunk_records(payload: &[u8], width: usize, remaining: u32) -> Result<(u32, &[u8]), SimError> {
    let (count, records) = payload
        .split_at_checked(4)
        .ok_or(SimError::ProtocolMismatch)?;
    let count = u32::from_le_bytes(count.try_into().unwrap());
    if !(1..=CHUNK_LIMIT.min(remaining)).contains(&count) || records.len() != count as usize * width
    {
        return Err(SimError::ProtocolMismatch);
    }
    Ok((count, records))
}

fn terminal_failure(
    status: i32,
    diagnostic: &[u8],
) -> Result<Option<(NativeStatus, String)>, SimError> {
    let diagnostic = std::str::from_utf8(diagnostic).map_err(|_| SimError::ProtocolMismatch)?;
    let status = match status {
        0 => return Ok(None),
        1 => NativeStatus::Invalid,
        2 => NativeStatus::Unsupported,
        3 => NativeStatus::ResourceLimit,
        4 => NativeStatus::Cancelled,
        5 => NativeStatus::Failure,
        6 => NativeStatus::State,
        7 => NativeStatus::Abi,
        8 => NativeStatus::Containment,
        9 => NativeStatus::Protocol,
        10 => NativeStatus::Timeout,
        11 => NativeStatus::Singular,
        12 => NativeStatus::NonConvergent,
        _ => return Err(SimError::ProtocolMismatch),
    };
    Ok(Some((status, diagnostic.to_owned())))
}

pub(super) enum ModelUpdate {
    Rows(Vec<ModelRow>),
    Events(Vec<ModelEvent>),
    Terminal(ModelCompletion, Option<(NativeStatus, String)>),
}

pub(super) struct ModelStream<'a> {
    job: &'a ModelJob<'a>,
    next: u32,
    sample_count: u32,
    event_count: u32,
    latest_row: Option<f64>,
    latest_events: [Option<f64>; MAX_CHANNELS],
    finished: bool,
}

impl<'a> ModelStream<'a> {
    pub(super) fn new(job: &'a ModelJob<'a>) -> Self {
        Self {
            job,
            next: 0,
            sample_count: 0,
            event_count: 0,
            latest_row: None,
            latest_events: [None; MAX_CHANNELS],
            finished: false,
        }
    }

    pub(super) fn receive(&mut self, frame: Frame) -> Result<ModelUpdate, SimError> {
        if self.finished
            || frame.run_id != self.job.run_id
            || frame.generation != self.job.generation
            || frame.sequence != self.next
        {
            return Err(SimError::ProtocolMismatch);
        }
        let update = match frame.kind {
            Kind::ChannelChunk if !self.job.channels.is_empty() => self.rows(&frame.payload)?,
            Kind::EventChunk if !self.job.event_names.is_empty() => self.events(&frame.payload)?,
            Kind::ModelTerminal => {
                let terminal = self.terminal(&frame.payload)?;
                self.finished = true;
                terminal
            }
            _ => return Err(SimError::ProtocolMismatch),
        };
        self.next += 1;
        Ok(update)
    }

    fn valid_time(&self, seconds: f64) -> bool {
        seconds.is_finite()
            && seconds >= 0.0
            && match self.job.analysis {
                Analysis::OperatingPoint => seconds == 0.0,
                Analysis::Transient { stop, .. } => seconds <= stop + time_tolerance(stop),
                _ => false,
            }
    }

    fn rows(&mut self, payload: &[u8]) -> Result<ModelUpdate, SimError> {
        let width = 8 + 16 * self.job.channels.len();
        let (count, records) =
            chunk_records(payload, width, self.job.sample_limit - self.sample_count)?;
        let mut rows = Vec::with_capacity(count as usize);
        let mut latest_row = self.latest_row;
        for record in records.chunks_exact(width) {
            let seconds = f64::from_le_bytes(record[..8].try_into().unwrap());
            if !self.valid_time(seconds) || latest_row.is_some_and(|previous| previous >= seconds) {
                return Err(SimError::ProtocolMismatch);
            }
            let values = channel_values(&record[8..], false)?;
            rows.push(ModelRow { seconds, values });
            latest_row = Some(seconds);
        }
        self.latest_row = latest_row;
        self.sample_count += count;
        Ok(ModelUpdate::Rows(rows))
    }

    fn events(&mut self, payload: &[u8]) -> Result<ModelUpdate, SimError> {
        let (count, records) = chunk_records(payload, 12, self.job.event_limit - self.event_count)?;
        let mut events = Vec::with_capacity(count as usize);
        let mut latest_events = self.latest_events;
        for record in records.as_chunks::<12>().0 {
            let seconds = f64::from_le_bytes(record[..8].try_into().unwrap());
            let [channel, state, strength, reserved] = record[8..].try_into().unwrap();
            let index = usize::from(channel);
            if index >= self.job.event_names.len()
                || state > 2
                || strength > 3
                || reserved != 0
                || !self.valid_time(seconds)
                || latest_events[index].is_some_and(|previous| previous > seconds)
            {
                return Err(SimError::ProtocolMismatch);
            }
            events.push(ModelEvent {
                seconds,
                channel,
                state,
                strength,
            });
            latest_events[index] = Some(seconds);
        }
        self.latest_events = latest_events;
        self.event_count += count;
        Ok(ModelUpdate::Events(events))
    }

    fn terminal(&self, payload: &[u8]) -> Result<ModelUpdate, SimError> {
        if !(12..=12 + MAX_DIAGNOSTIC).contains(&payload.len()) {
            return Err(SimError::ProtocolMismatch);
        }
        let status = i32::from_le_bytes(payload[..4].try_into().unwrap());
        let sample_count = u32::from_le_bytes(payload[4..8].try_into().unwrap());
        let event_count = u32::from_le_bytes(payload[8..12].try_into().unwrap());
        if sample_count != self.sample_count || event_count != self.event_count {
            return Err(SimError::ProtocolMismatch);
        }
        let failure = terminal_failure(status, &payload[12..])?;
        if failure.is_none() {
            let complete_rows = self.job.channels.is_empty()
                || match self.job.analysis {
                    Analysis::OperatingPoint => sample_count == 1,
                    Analysis::Transient { stop, .. } => self
                        .latest_row
                        .is_some_and(|axis| (axis - stop).abs() <= time_tolerance(stop)),
                    _ => false,
                };
            if !complete_rows || self.latest_events[..self.job.event_names.len()].contains(&None) {
                return Err(SimError::ProtocolMismatch);
            }
        }
        Ok(ModelUpdate::Terminal(
            ModelCompletion {
                sample_count,
                event_count,
            },
            failure,
        ))
    }
}

fn time_tolerance(stop: f64) -> f64 {
    (stop * 1e-9).max(1e-15)
}

#[cfg(test)]
mod tests {
    use super::super::{Observation, ObservationKind, Placement};
    use super::*;

    const CHANNELS: [Observation<'static>; 1] = [Observation {
        kind: ObservationKind::Voltage,
        name: "n6",
    }];
    const PLACEMENTS: [Placement<'static>; 1] = [Placement {
        model: 1,
        nodes: &[1, 2, 6, 0, 0, 7, 0, 8, 0, 0, 10, 0, 0, 9],
    }];

    fn model() -> ModelJob<'static> {
        ModelJob {
            run_id: 7,
            generation: 9,
            deck: "Vdd n9 0 5",
            sample_limit: 900,
            event_limit: 32,
            analysis: Analysis::Transient {
                step: 1e-9,
                stop: 120e-9,
            },
            channels: &CHANNELS,
            event_names: &["x1.x1.dy"],
            placements: &PLACEMENTS,
        }
    }

    fn model_response(kind: Kind, sequence: u32, payload: Vec<u8>) -> Frame {
        Frame {
            kind,
            run_id: 7,
            generation: 9,
            sequence,
            payload,
        }
    }

    fn events(seconds: f64, channel: u8, state: u8, reserved: u8) -> Vec<u8> {
        [
            &1_u32.to_le_bytes()[..],
            &seconds.to_le_bytes(),
            &[channel, state, 0, reserved],
        ]
        .concat()
    }

    fn rows(seconds: f64, volts: f64) -> Vec<u8> {
        [
            &1_u32.to_le_bytes()[..],
            &seconds.to_le_bytes(),
            &volts.to_le_bytes(),
            &0.0_f64.to_le_bytes(),
        ]
        .concat()
    }

    fn model_terminal(status: i32, rows: u32, events: u32) -> Vec<u8> {
        [
            &status.to_le_bytes()[..],
            &rows.to_le_bytes(),
            &events.to_le_bytes(),
        ]
        .concat()
    }

    #[test]
    fn model_job_matches_worker_payload_and_capabilities() {
        let job = model();
        let frame = Frame::model_job(&job).unwrap();
        let expected = [
            &b"\x0a\0\0\0\x84\x03\0\0\x20\0\0\0\x01\x01\x01\0"[..],
            &1e-9_f64.to_le_bytes(),
            &120e-9_f64.to_le_bytes(),
            b"Vdd n9 0 5\x01\x02n6\x08x1.x1.dy\x01\x0e",
            b"\x01\0\x02\0\x06\0\0\0\0\0\x07\0\0\0\x08\0\0\0\0\0\x0a\0\0\0\0\0\x09\0",
        ]
        .concat();
        assert_eq!(frame, model_response(Kind::ModelJob, 0, expected));
        let mut encoded = Vec::new();
        frame.write_to(&mut encoded).unwrap();
        assert_eq!(&encoded[..8], b"CSEP\x01\0\x0a\0");
        assert_eq!(Frame::read_from(&mut encoded.as_slice()), Ok(Some(frame)));
        let mixed = ANALOG | DIGITAL | MIXED;
        let hello = Frame::hello_for(mixed);
        assert_eq!(hello.payload, mixed.to_le_bytes());
        let mut ack = Frame {
            kind: Kind::Ack,
            ..hello
        };
        assert_eq!(ack.ack_for(mixed), Ok(()));
        ack.payload = (ANALOG | DIGITAL).to_le_bytes().to_vec();
        assert_eq!(ack.ack_for(mixed), Err(SimError::MixedSignalUnavailable));
        ack.payload = (mixed | 0x100).to_le_bytes().to_vec();
        assert_eq!(ack.ack_for(mixed), Err(SimError::ProtocolMismatch));
    }

    #[test]
    fn model_stream_checks_event_channels_and_terminal_counts() {
        let job = model();
        let mut stream = ModelStream::new(&job);
        assert!(matches!(
            stream.receive(model_response(Kind::EventChunk, 0, events(0.0, 0, 2, 1))),
            Err(SimError::ProtocolMismatch)
        ));
        assert!(
            matches!(stream.receive(model_response(Kind::EventChunk, 0, events(0.0, 0, 2, 0))), Ok(ModelUpdate::Events(points)) if points.len() == 1 && points[0].state == 2)
        );
        assert!(
            matches!(stream.receive(model_response(Kind::ChannelChunk, 1, rows(120e-9, 4.9))), Ok(ModelUpdate::Rows(rows)) if rows.len() == 1 && rows[0].values == [(4.9, 0.0)])
        );
        assert!(matches!(
            stream.receive(model_response(
                Kind::ModelTerminal,
                2,
                model_terminal(4, 1, 0)
            )),
            Err(SimError::ProtocolMismatch)
        ));
        assert!(matches!(
            stream.receive(model_response(
                Kind::ModelTerminal,
                2,
                model_terminal(0, 1, 1)
            )),
            Ok(ModelUpdate::Terminal(
                ModelCompletion {
                    sample_count: 1,
                    event_count: 1
                },
                None
            ))
        ));
    }

    #[test]
    fn model_stream_rejects_partial_success_and_accepts_typed_failure() {
        let job = model();
        let mut stream = ModelStream::new(&job);
        assert!(matches!(
            stream.receive(model_response(Kind::ChannelChunk, 0, rows(10e-9, 0.8))),
            Ok(ModelUpdate::Rows(_))
        ));
        assert!(matches!(
            stream.receive(model_response(
                Kind::ModelTerminal,
                1,
                model_terminal(0, 1, 0)
            )),
            Err(SimError::ProtocolMismatch)
        ));
        let mut terminal = model_terminal(12, 1, 0);
        terminal.extend_from_slice(b"nonconvergent");
        assert!(
            matches!(stream.receive(model_response(Kind::ModelTerminal, 1, terminal)), Ok(ModelUpdate::Terminal(ModelCompletion { sample_count: 1, event_count: 0 }, Some((NativeStatus::NonConvergent, message)))) if message == "nonconvergent")
        );
    }

    #[test]
    fn numerical_model_job_uses_the_operating_point_profile() {
        let placement = [Placement {
            model: CIDER_SLOT,
            nodes: &[1, 0],
        }];
        let job = ModelJob {
            event_limit: 0,
            analysis: Analysis::OperatingPoint,
            event_names: &[],
            placements: &placement,
            ..model()
        };
        let frame = Frame::model_job(&job).unwrap();
        assert_eq!(&frame.payload[12..16], &[1, 0, 1, 1]);
        assert_eq!(&frame.payload[16..32], &[0; 16]);
        let mut invalid = job;
        invalid.placements = &PLACEMENTS;
        assert_eq!(Frame::model_job(&invalid), Err(SimError::Unexecutable));
        invalid = model();
        invalid.event_names = &["x1.x1.dy", "X1.x1.dy"];
        assert_eq!(Frame::model_job(&invalid), Err(SimError::Unexecutable));
    }

    #[test]
    fn model_stream_orders_events_per_channel_and_fences_terminal() {
        let job = ModelJob {
            channels: &[],
            event_names: &["x1.x1.dy", "x1.x2.dy"],
            event_limit: 2,
            ..model()
        };
        let mut stream = ModelStream::new(&job);
        for (sequence, seconds, channel) in [(0, 1e-9, 0), (1, 0.0, 1)] {
            assert!(matches!(
                stream.receive(model_response(
                    Kind::EventChunk,
                    sequence,
                    events(seconds, channel, 1, 0)
                )),
                Ok(ModelUpdate::Events(_))
            ));
            if sequence == 0 {
                assert!(matches!(
                    stream.receive(model_response(Kind::EventChunk, 1, events(0.0, 0, 0, 0))),
                    Err(SimError::ProtocolMismatch)
                ));
            }
        }
        assert!(matches!(
            stream.receive(model_response(Kind::EventChunk, 2, events(1e-9, 0, 0, 0))),
            Err(SimError::ProtocolMismatch)
        ));
        assert!(matches!(
            stream.receive(model_response(
                Kind::ModelTerminal,
                2,
                model_terminal(0, 0, 2)
            )),
            Ok(ModelUpdate::Terminal(
                ModelCompletion {
                    sample_count: 0,
                    event_count: 2
                },
                None
            ))
        ));
        assert!(matches!(
            stream.receive(model_response(
                Kind::ModelTerminal,
                3,
                model_terminal(0, 0, 2)
            )),
            Err(SimError::ProtocolMismatch)
        ));
    }

    #[test]
    fn csep_hello_has_exact_cross_implementation_bytes() {
        let expected = [
            b'C', b'S', b'E', b'P', 1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 4, 0, 0, 0, 1, 0, 0, 0,
        ];
        let mut encoded = Vec::new();
        Frame::hello_for(ANALOG).write_to(&mut encoded).unwrap();
        assert_eq!(encoded, expected);
        assert_eq!(
            Frame::read_from(&mut expected.as_slice()),
            Ok(Some(Frame::hello_for(ANALOG)))
        );
    }

    #[test]
    fn invalid_version_size_and_truncation_are_distinct_from_eof() {
        let mut bytes = Vec::new();
        Frame::hello_for(ANALOG).write_to(&mut bytes).unwrap();
        assert_eq!(Frame::read_from(&mut (&[][..])), Ok(None));
        assert_eq!(
            Frame::read_from(&mut &bytes[..31]),
            Err(SimError::ProtocolMismatch)
        );
        assert_eq!(
            Frame::read_from(&mut &bytes[..35]),
            Err(SimError::ProtocolMismatch)
        );
        bytes[4] = 2;
        assert_eq!(
            Frame::read_from(&mut &bytes[..]),
            Err(SimError::ProtocolMismatch)
        );
        bytes[4] = 1;
        bytes[28..32].copy_from_slice(&(MAX_PAYLOAD as u32 + 1).to_le_bytes());
        assert_eq!(
            Frame::read_from(&mut &bytes[..]),
            Err(SimError::ProtocolMismatch)
        );
    }

    #[test]
    fn stream_rejects_stale_generation_and_incomplete_success() {
        let job = AnalogJob {
            run_id: 7,
            generation: 12,
            deck: "V1 out 0 1",
            node: "out",
            sample_limit: 2,
            analysis: Analysis::OperatingPoint,
        };
        let mut stream = Stream::new(&job);
        let mut frame = Frame {
            kind: Kind::Terminal,
            run_id: 7,
            generation: 11,
            sequence: 0,
            payload: vec![0; 8],
        };
        assert!(matches!(
            stream.receive(frame),
            Err(SimError::ProtocolMismatch)
        ));
        frame = Frame {
            kind: Kind::Terminal,
            run_id: 7,
            generation: 12,
            sequence: 0,
            payload: vec![0; 8],
        };
        assert!(matches!(
            stream.receive(frame),
            Err(SimError::ProtocolMismatch)
        ));
        let mut payload = vec![1, 0, 0, 0];
        payload.extend(0.0_f64.to_le_bytes());
        payload.extend(6.0_f64.to_le_bytes());
        let chunk = Frame {
            kind: Kind::Chunk,
            run_id: 7,
            generation: 12,
            sequence: 0,
            payload,
        };
        assert!(
            matches!(stream.receive(chunk), Ok(Update::Chunk(samples)) if samples == [Sample { seconds: 0.0, volts: 6.0 }])
        );
        let early = Frame {
            kind: Kind::Terminal,
            run_id: 7,
            generation: 12,
            sequence: 1,
            payload: vec![0; 8],
        };
        assert!(matches!(
            stream.receive(early),
            Err(SimError::ProtocolMismatch)
        ));
        let done = Frame {
            kind: Kind::Terminal,
            run_id: 7,
            generation: 12,
            sequence: 1,
            payload: vec![0, 0, 0, 0, 1, 0, 0, 0],
        };
        assert!(matches!(
            stream.receive(done),
            Ok(Update::Terminal(1, None))
        ));
    }
}
