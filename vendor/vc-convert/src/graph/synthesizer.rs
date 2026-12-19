//! Top-level synthesizer graph assembly: inputs/outputs, posterior
//! sampling, checkpoint validation, and export metadata.
//!
//! Ported from rvc-onnx-web (https://github.com/visgotti/rvc-onnx-web),
//! MIT License — `buildSynthesizerGraph` in `src/synthesizer-builder.ts`
//! plus `buildOnnxModel` in `src/onnx-builder.ts`.

use anyhow::{bail, Result};

use crate::checkpoint::ParsedCheckpoint;
use crate::onnx::{DataType, Graph, Model};

use super::{decoder, flow, text_encoder, Fixed, GraphBuilder, Sym};

/// Check dimensions before using anything from the pickle for arithmetic
/// or allocations. The embedding table, not config[15], sets speaker count.
fn validate_checkpoint(checkpoint: &ParsedCheckpoint) -> Result<()> {
    let config = &checkpoint.config;
    if !matches!(config.sr, 32_000 | 40_000 | 48_000) {
        bail!("unsupported RVC sample rate; expected 32, 40 or 48 kHz");
    }
    if !(2..=4096).contains(&config.inter_channels)
        || !config.inter_channels.is_multiple_of(2)
        || !(1..=4096).contains(&config.hidden_channels)
        || !(1..=64).contains(&config.n_layers)
        || !(1..=256).contains(&config.kernel_size)
    {
        bail!("invalid RVC encoder configuration");
    }
    let speakers = &checkpoint.weight("emb_g.weight")?.shape;
    let phone = &checkpoint.weight("enc_p.emb_phone.weight")?.shape;
    if speakers.len() != 2
        || speakers[1] != config.gin_channels
        || phone.as_slice() != [config.hidden_channels, checkpoint.version.hidden_dim()]
    {
        bail!("incompatible RVC speaker or phone embedding dimensions");
    }
    if checkpoint.use_f0
        && checkpoint.weight("enc_p.emb_pitch.weight")?.shape != [256, config.hidden_channels]
    {
        bail!("invalid RVC pitch embedding dimensions");
    }
    let frame_hop = config
        .upsample_rates
        .iter()
        .try_fold(1usize, |a, &b| a.checked_mul(b));
    if config.upsample_rates.is_empty()
        || config.upsample_rates.len() > 8
        || config.upsample_rates.len() != config.upsample_kernel_sizes.len()
        || config.upsample_rates.iter().any(|&r| r == 0 || r > 64)
        || config
            .upsample_rates
            .iter()
            .zip(&config.upsample_kernel_sizes)
            .any(|(&u, &k)| k < u || k > 256)
        || frame_hop.and_then(|h| h.checked_mul(100)) != Some(config.sr as usize)
    {
        bail!("invalid decoder configuration: upsampling must match the 10 ms sample-rate grid");
    }
    if config.resblock != "1"
        || config.resblock_kernel_sizes.len() != config.resblock_dilation_sizes.len()
        || config
            .resblock_kernel_sizes
            .iter()
            .any(|&k| k == 0 || k > 256)
        || config
            .resblock_dilation_sizes
            .iter()
            .any(|dilations| dilations.is_empty() || dilations.iter().any(|&d| d == 0 || d > 4096))
    {
        bail!("unsupported decoder residual-block configuration");
    }
    Ok(())
}

pub(crate) fn build_models(checkpoint: &ParsedCheckpoint) -> Result<(Model, Model, usize)> {
    validate_checkpoint(checkpoint)?;

    let config = &checkpoint.config;
    let use_f0 = checkpoint.use_f0;
    let hidden_dim = checkpoint.version.hidden_dim();
    let mut b = GraphBuilder::new(&checkpoint.weights);

    // ---- inputs -----------------------------------------------------------
    b.inputs.push(GraphBuilder::value_info(
        "phone",
        DataType::Float,
        &[Fixed(1), Sym("phone_len"), Fixed(hidden_dim as i64)],
    ));
    b.inputs.push(GraphBuilder::value_info(
        "phone_lengths",
        DataType::Int64,
        &[Sym("batch")],
    ));
    if use_f0 {
        b.inputs.push(GraphBuilder::value_info(
            "pitch",
            DataType::Int64,
            &[Fixed(1), Sym("phone_len")],
        ));
        b.inputs.push(GraphBuilder::value_info(
            "pitchf",
            DataType::Float,
            &[Fixed(1), Sym("phone_len")],
        ));
    }
    b.inputs.push(GraphBuilder::value_info(
        "ds",
        DataType::Int64,
        &[Sym("batch")],
    ));
    b.inputs.push(GraphBuilder::value_info(
        "rnd",
        DataType::Float,
        &[
            Fixed(1),
            Fixed(config.inter_channels as i64),
            Sym("phone_len"),
        ],
    ));
    // ---- speaker embedding: g = emb_g(ds).unsqueeze(-1) --------------------
    let emb_g = b.add_weight("emb_g.weight")?;
    let g_flat = b.unique("g_flat");
    b.gather(&emb_g, "ds", &g_flat, 0);
    let unsqueeze_axes = b.add_i64("unsqueeze_axes_neg1", vec![-1], vec![1]);
    let g = b.unique("g");
    b.unsqueeze(&g_flat, &unsqueeze_axes, &g);

    // ---- text encoder ------------------------------------------------------
    let enc = text_encoder::build_text_encoder(&mut b, config, use_f0)?;

    // ---- posterior sampling: z_p = (m_p + exp(logs_p)·rnd·0.66666)·mask ----
    let exp_logs_p = b.unary_new("Exp", &enc.logs_p, "exp_logs_p");
    let noise_scale = b.add_scalar("noise_scale", 0.66666);
    let scaled_noise = b.binary_new("Mul", "rnd", &noise_scale, "scaled_noise");
    let exp_noise = b.binary_new("Mul", &exp_logs_p, &scaled_noise, "exp_noise");
    let z_p_pre_mask = b.binary_new("Add", &enc.m_p, &exp_noise, "z_p_pre_mask");
    let z_p = b.binary_new("Mul", &z_p_pre_mask, &enc.x_mask, "z_p");

    // ---- flow (reverse) ----------------------------------------------------
    let z = flow::build_residual_coupling_block(&mut b, config, &z_p, &enc.x_mask, &g)?;
    let z_masked = b.binary_new("Mul", &z, &enc.x_mask, "z_masked");

    // Attention, flow, random excitation and cumulative phase must span the
    // full utterance window. Only the local convolutions can be tiled.
    decoder::build_conditioning(&mut b, config, &z_masked, &g, use_f0)?;
    let channels = *b
        .weight_shape("dec.conv_pre.weight")?
        .first()
        .ok_or_else(|| anyhow::anyhow!("missing decoder channels"))?;
    b.outputs.push(GraphBuilder::value_info(
        "conditioning",
        DataType::Float,
        &[Fixed(1), Sym("phone_len"), Fixed(channels as i64)],
    ));
    if use_f0 {
        b.outputs.push(GraphBuilder::value_info(
            "source",
            DataType::Float,
            &[Fixed(1), Fixed(1), Sym("audio_len")],
        ));
    }
    let conditioning = model(b, checkpoint, "RVC_Conditioning");
    let mut b = GraphBuilder::new(&checkpoint.weights);
    b.inputs.clone_from(&conditioning.graph.outputs);
    let audio = decoder::build_decoder(&mut b, config, use_f0)?;

    // ---- outputs -----------------------------------------------------------
    b.outputs.push(GraphBuilder::value_info(
        "audio",
        DataType::Float,
        &[Sym("batch"), Fixed(1), Sym("audio_len")],
    ));
    if !b.rename_node_output(&audio, "audio") {
        b.unary("Identity", &audio, "audio");
    }

    let context = decoder::context(config, &b, use_f0)?;
    Ok((conditioning, model(b, checkpoint, "RVC_Decoder"), context))
}

fn model(b: GraphBuilder<'_>, checkpoint: &ParsedCheckpoint, name: &str) -> Model {
    let metadata = serde_json::json!({
        "f0": checkpoint.use_f0,
        "samplingRate": checkpoint.config.sr,
        "version": checkpoint.version.as_str(),
    });
    Model {
        ir_version: 8,
        opset_version: 20,
        producer_name: "vc-convert".to_owned(),
        producer_version: env!("CARGO_PKG_VERSION").to_owned(),
        metadata_props: vec![("metadata".to_owned(), metadata.to_string())],
        graph: Graph {
            name: name.to_owned(),
            nodes: b.nodes,
            inputs: b.inputs,
            outputs: b.outputs,
            initializers: b.initializers,
        },
    }
}
