//! Persist validated CSEP batches as NCAP3 without buffering a whole waveform.

use super::{Analysis, ChannelJob, CsepError, CsepWorker, ModelJob, Observation, ObservationKind};
use crate::simulator::SimError;
use cirnet_contracts_native::capture::scientific::{
    Analysis as CaptureAnalysis, Artifact, Channel, DigitalOrigin, Encoder, Encoding, Group,
    Header, LogicEvent, Provenance,
};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const ROWS_PER_CHUNK: usize = 64;

impl CsepWorker {
    /// Write the original validated analog/complex rows. The caller must use a
    /// provisional destination and publish only after this returns success.
    pub fn capture_channels<W: Write>(
        &self,
        job: ChannelJob<'_>,
        capture_id: &str,
        output: W,
        timeout: Duration,
        stop: &AtomicBool,
    ) -> Result<Artifact<W>, CsepError> {
        let analysis = capture_analysis(job.analysis, job.source)?;
        let axis = !matches!(job.analysis, Analysis::OperatingPoint);
        let complex = matches!(job.analysis, Analysis::LinearAc { .. });
        let group = channel_group(analysis, job.channels, complex);
        let header =
            self.capture_header(capture_id, (job.run_id, job.generation), vec![group], &[])?;
        let mut encoder = Encoder::new(output, header).map_err(capture_error)?;
        let mut buffer = ChannelBuffer::new(job.channels.len(), axis, complex);
        self.run_channels(job, timeout, stop, |rows| {
            buffer.write(
                &mut encoder,
                rows.iter().map(|row| (row.axis, row.values.as_slice())),
            )
        })?;
        finish(encoder, stop)
    }

    /// Write Mixed, Digital or numerical OP data to a provisional NCAP3
    /// destination. The spool directory is selected by the service, never by the project.
    pub fn capture_models<W: Write>(
        &self,
        job: ModelJob<'_>,
        capture_id: &str,
        output: W,
        spool_directory: &Path,
        timeout: Duration,
        stop: &AtomicBool,
    ) -> Result<Artifact<W>, CsepError> {
        if stop.load(Ordering::Acquire) {
            return Err(SimError::Cancelled.into());
        }
        let analysis = capture_analysis(job.analysis, None)?;
        let axis = !matches!(job.analysis, Analysis::OperatingPoint);
        let mut groups = Vec::new();
        if !job.channels.is_empty() {
            groups.push(channel_group(analysis, job.channels, false));
        }
        let event_group = groups.len() as u16;
        if !job.event_names.is_empty() {
            groups.push(Group::Digital {
                id: "native_events".into(),
                signals: job
                    .event_names
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect(),
                origin: DigitalOrigin::Native,
            });
        }
        let slots = job
            .placements
            .iter()
            .map(|placement| placement.model)
            .collect::<Vec<_>>();
        let header =
            self.capture_header(capture_id, (job.run_id, job.generation), groups, &slots)?;
        let mut writer = Encoder::new(output, header).map_err(capture_error)?;
        let mut rows = ChannelBuffer::new(job.channels.len(), axis, false);
        let mut events = EventSpool::new(spool_directory, job.event_names.len(), job.event_limit)?;
        self.run_models(
            job,
            timeout,
            stop,
            |chunk| {
                rows.write(
                    &mut writer,
                    chunk.iter().map(|row| (row.seconds, row.values.as_slice())),
                )
            },
            |chunk| {
                for event in chunk {
                    events.push(
                        u16::from(event.channel),
                        event.seconds,
                        event.state,
                        event.strength,
                    )?;
                }
                Ok(())
            },
        )?;
        events.merge(&mut writer, event_group, stop)?;
        finish(writer, stop)
    }

    fn capture_header(
        &self,
        id: &str,
        job: (u64, u64),
        groups: Vec<Group>,
        slots: &[u8],
    ) -> Result<Header, SimError> {
        let mut models = slots.to_vec();
        models.sort_unstable();
        models.dedup();
        let model_catalog_sha256 = if models.is_empty() {
            None
        } else {
            Some(
                self.models
                    .as_ref()
                    .ok_or(SimError::BackendUnavailable)?
                    .catalog_sha256
                    .clone(),
            )
        };
        Ok(Header {
            capture_id: id.into(),
            run_id: job.0.to_string(),
            generation: job.1.to_string(),
            provenance: Provenance::Simulation {
                engine_sha256: self.native.digest().into(),
                model_catalog_sha256,
                models: models.iter().map(|slot| format!("slot:{slot}")).collect(),
            },
            groups,
        })
    }
}

fn capture_error(error: std::io::Error) -> SimError {
    match error.kind() {
        std::io::ErrorKind::InvalidData => SimError::ProtocolMismatch,
        std::io::ErrorKind::StorageFull => SimError::CaptureLimit,
        _ => SimError::DriverError,
    }
}

fn finish<W: Write>(encoder: Encoder<W>, stop: &AtomicBool) -> Result<Artifact<W>, CsepError> {
    if stop.load(Ordering::Acquire) {
        return Err(SimError::Cancelled.into());
    }
    let artifact = encoder.finish().map_err(capture_error)?;
    if stop.load(Ordering::Acquire) {
        return Err(SimError::Cancelled.into());
    }
    Ok(artifact)
}

fn capture_analysis(analysis: Analysis, source: Option<&str>) -> Result<CaptureAnalysis, SimError> {
    Ok(match analysis {
        Analysis::OperatingPoint => CaptureAnalysis::OperatingPoint,
        Analysis::Transient { .. } => CaptureAnalysis::Transient,
        Analysis::LinearAc { .. } => CaptureAnalysis::Ac,
        Analysis::DcSweep { start, stop, .. } => {
            let source = source.ok_or(SimError::Unexecutable)?;
            let unit = match source.as_bytes().first() {
                Some(b'V' | b'v') => "V",
                Some(b'I' | b'i') => "A",
                _ => return Err(SimError::Unexecutable),
            };
            CaptureAnalysis::DcSweep {
                source: source.into(),
                unit: unit.into(),
                descending: stop < start,
            }
        }
    })
}

fn channel_group(
    analysis: CaptureAnalysis,
    observations: &[Observation<'_>],
    complex: bool,
) -> Group {
    let encoding = if complex {
        Encoding::Complex128
    } else {
        Encoding::Float64
    };
    Group::Scientific {
        id: "observations".into(),
        analysis,
        channels: observations
            .iter()
            .map(|observation| {
                let (prefix, unit) = match observation.kind {
                    ObservationKind::Voltage => ("voltage", "V"),
                    ObservationKind::BranchCurrent => ("current", "A"),
                };
                Channel {
                    id: format!("{prefix}:{}", observation.name),
                    unit: unit.into(),
                    encoding,
                }
            })
            .collect(),
    }
}

struct ChannelBuffer {
    axis: Option<Vec<f64>>,
    columns: Vec<Vec<u8>>,
    complex: bool,
}

impl ChannelBuffer {
    fn new(channels: usize, axis: bool, complex: bool) -> Self {
        Self {
            axis: axis.then(|| Vec::with_capacity(ROWS_PER_CHUNK)),
            columns: (0..channels)
                .map(|_| Vec::with_capacity(ROWS_PER_CHUNK * if complex { 16 } else { 8 }))
                .collect(),
            complex,
        }
    }

    fn write<'a, W: Write>(
        &mut self,
        out: &mut Encoder<W>,
        rows: impl Iterator<Item = (f64, &'a [(f64, f64)])>,
    ) -> Result<(), SimError> {
        if let Some(axis) = &mut self.axis {
            axis.clear();
        }
        for column in &mut self.columns {
            column.clear();
        }
        let mut count = 0;
        for (coordinate, values) in rows {
            count += 1;
            if let Some(axis) = &mut self.axis {
                axis.push(coordinate);
            }
            for (column, &(real, imaginary)) in self.columns.iter_mut().zip(values) {
                column.extend_from_slice(&real.to_le_bytes());
                if self.complex {
                    column.extend_from_slice(&imaginary.to_le_bytes());
                }
            }
        }
        let columns: Vec<_> = self.columns.iter().map(Vec::as_slice).collect();
        out.scientific(0, count, self.axis.as_deref().unwrap_or_default(), &columns)
            .map_err(capture_error)
    }
}

const SPOOLED_BYTES: usize = 10;

pub(in crate::simulator) struct EventSpool {
    files: Vec<BufWriter<File>>,
    counts: Vec<u32>,
    total: u32,
    limit: u32,
}

impl EventSpool {
    pub(in crate::simulator) fn new(
        root: &Path,
        channels: usize,
        limit: u32,
    ) -> Result<Self, SimError> {
        if channels > 16 || limit > 100_000 {
            return Err(SimError::CaptureLimit);
        }
        let files = (0..channels)
            .map(|_| tempfile::tempfile_in(root).map(BufWriter::new))
            .collect::<std::io::Result<_>>()
            .map_err(capture_error)?;
        Ok(Self {
            files,
            counts: vec![0; channels],
            total: 0,
            limit,
        })
    }

    pub(in crate::simulator) fn push(
        &mut self,
        channel: u16,
        seconds: f64,
        state: u8,
        strength: u8,
    ) -> Result<(), SimError> {
        if self.total == self.limit {
            return Err(SimError::EventLimit);
        }
        let index = usize::from(channel);
        let mut bytes = [0; SPOOLED_BYTES];
        bytes[..8].copy_from_slice(&seconds.to_le_bytes());
        bytes[8] = state;
        bytes[9] = strength;
        self.files
            .get_mut(index)
            .ok_or(SimError::ProtocolMismatch)?
            .write_all(&bytes)
            .map_err(capture_error)?;
        self.counts[index] += 1;
        self.total += 1;
        Ok(())
    }

    fn merge<W: Write>(
        self,
        encoder: &mut Encoder<W>,
        group: u16,
        stop: &AtomicBool,
    ) -> Result<(), SimError> {
        let mut chunk = Vec::with_capacity(ROWS_PER_CHUNK);
        self.visit(stop, |event| {
            chunk.push(event);
            if chunk.len() == ROWS_PER_CHUNK {
                encoder.digital(group, &chunk).map_err(capture_error)?;
                chunk.clear();
            }
            Ok(())
        })?;
        if !chunk.is_empty() {
            encoder.digital(group, &chunk).map_err(capture_error)?;
        }
        Ok(())
    }

    pub(in crate::simulator) fn visit(
        self,
        stop: &AtomicBool,
        mut output: impl FnMut(LogicEvent) -> Result<(), SimError>,
    ) -> Result<(), SimError> {
        let mut cursors = self
            .files
            .into_iter()
            .zip(self.counts)
            .enumerate()
            .map(|(index, (file, remaining))| {
                let mut file = file
                    .into_inner()
                    .map_err(|error| capture_error(error.into_error()))?;
                file.rewind().map_err(capture_error)?;
                let mut cursor = EventCursor {
                    reader: BufReader::new(file),
                    channel: index as u16,
                    remaining,
                    head: None,
                };
                cursor.advance()?;
                Ok(cursor)
            })
            .collect::<Result<Vec<_>, SimError>>()?;
        loop {
            if stop.load(Ordering::Acquire) {
                return Err(SimError::Cancelled);
            }
            let earliest = cursors
                .iter_mut()
                .filter_map(|cursor| cursor.head.map(|head| (head, cursor)))
                .min_by(|(left, _), (right, _)| {
                    left.seconds
                        .total_cmp(&right.seconds)
                        .then(left.channel.cmp(&right.channel))
                });
            let Some((event, cursor)) = earliest else {
                break;
            };
            output(event)?;
            cursor.advance()?;
        }
        Ok(())
    }
}

struct EventCursor {
    reader: BufReader<File>,
    channel: u16,
    remaining: u32,
    head: Option<LogicEvent>,
}

impl EventCursor {
    fn advance(&mut self) -> Result<(), SimError> {
        if self.remaining == 0 {
            self.head = None;
            return Ok(());
        }
        let mut bytes = [0; SPOOLED_BYTES];
        self.reader.read_exact(&mut bytes).map_err(capture_error)?;
        self.head = Some(LogicEvent {
            seconds: f64::from_le_bytes(bytes[..8].try_into().unwrap()),
            channel: self.channel,
            state: bytes[8],
            strength: Some(bytes[9]),
        });
        self.remaining -= 1;
        Ok(())
    }
}
