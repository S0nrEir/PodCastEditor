use crate::audio::{PcmWav, Track, write_pcm};
use anyhow::Result;
use rubato::{
    Resampler, SincFixedOut, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use std::io::Read;

pub(super) fn frames_at_rate(track: &Track, rate: u32) -> u64 {
    let frames = (u128::from(track.frames) * u128::from(rate) + u128::from(track.rate / 2))
        / u128::from(track.rate);
    frames.max(1).try_into().unwrap_or(u64::MAX)
}

pub(super) fn write(track: &Track, wav: &mut PcmWav<'_>) -> Result<()> {
    let spec = wav.spec();
    let mut reader = track.reader(&track.original(), 0)?;
    if (track.rate, track.channels) == (spec.sample_rate, spec.channels) {
        return write_pcm(wav, reader, track.frames);
    }

    let channels = usize::from(spec.channels);
    let source_channels = usize::from(track.channels);
    let ratio = f64::from(spec.sample_rate) / f64::from(track.rate);
    let chunk = (2048.0 * ratio).clamp(1.0, 2048.0) as usize;
    let mut resampler = if track.rate == spec.sample_rate {
        None
    } else {
        let window = WindowFunction::Blackman2;
        let params = SincInterpolationParameters {
            sinc_len: 128,
            f_cutoff: rubato::calculate_cutoff(128, window),
            oversampling_factor: 128,
            interpolation: SincInterpolationType::Linear,
            window,
        };
        Some(SincFixedOut::<f32>::new(
            ratio, 1.0, params, chunk, channels,
        )?)
    };
    let mut input = vec![Vec::new(); channels];
    let mut output = vec![vec![0.0; chunk]; channels];
    let mut bytes = Vec::new();
    let mut remaining_input = track.frames;
    let mut remaining_output = frames_at_rate(track, spec.sample_rate);
    while remaining_output > 0 {
        let needed = resampler
            .as_ref()
            .map_or(chunk, Resampler::input_frames_next);
        let count = remaining_input.min(needed as u64) as usize;
        bytes.resize(count * source_channels * 2, 0);
        reader.read_exact(&mut bytes)?;
        remaining_input -= count as u64;

        // Fold surplus source channels into the corresponding output channel.
        // A mono source is duplicated; stereo into mono uses both channels equally.
        for (channel, plane) in input.iter_mut().enumerate() {
            plane.resize(needed, 0.0);
            let first = channel % source_channels;
            let contributors = (source_channels - first).div_ceil(channels);
            for (sample, frame) in plane
                .iter_mut()
                .zip(bytes.chunks_exact(2 * source_channels))
            {
                let sum: i32 = frame
                    .chunks_exact(2)
                    .skip(first)
                    .step_by(channels)
                    .map(|b| i32::from(i16::from_le_bytes([b[0], b[1]])))
                    .sum();
                *sample = sum as f32 / contributors as f32;
            }
            // Flush the filter tail after the last source frame.
            plane[count..].fill(0.0);
        }
        let planes = if let Some(resampler) = &mut resampler {
            resampler.process_into_buffer(&input, &mut output, None)?;
            &output
        } else {
            &input
        };
        // SincFixedOut requests its lookahead in the first input block.
        // Its first output already belongs to the start of the clip.
        let n = remaining_output.min(chunk as u64) as usize;
        let mut block = wav.get_i16_writer((n * channels) as u32);
        for i in 0..n {
            for plane in planes {
                block.write_sample(plane[i].round() as i16);
            }
        }
        block.flush()?;
        remaining_output -= n as u64;
    }
    Ok(())
}
