//! HiFiGAN / GeneratorNSF decoder: upsampling ConvTranspose stack with
//! multi-receptive-field ResBlocks and NSF source injection.
//!
//! Ported from rvc-onnx-web (https://github.com/visgotti/rvc-onnx-web),
//! MIT License — `buildHiFiGANDecoder` / `buildResBlock` /
//! `buildGeneratorNSF` in `src/synthesizer-builder.ts`.

use anyhow::{anyhow, Result};

use crate::checkpoint::RvcConfig;

use super::{nsf, weight_norm, GraphBuilder};

/// Trace the decoder's receptive field back to 10 ms frames. Include the
/// longest parallel residual branch, transpose padding and NSF source halo.
pub(crate) fn context(config: &RvcConfig, b: &GraphBuilder<'_>, use_f0: bool) -> Result<usize> {
    let residual = config
        .resblock_kernel_sizes
        .iter()
        .zip(&config.resblock_dilation_sizes)
        .map(|(&k, ds)| ds.iter().map(|d| (k - 1) * (d + 1) / 2).sum::<usize>())
        .max()
        .unwrap_or(0);
    let mut radius = 3; // final seven-tap convolution
    let mut stride = 1;
    for i in (0..config.upsample_rates.len()).rev() {
        let rate = config.upsample_rates[i];
        let mut pad = (config.upsample_kernel_sizes[i] - rate).div_ceil(2);
        if use_f0 {
            let kernel = b.weight_shape(&format!("dec.noise_convs.{i}.weight"))?[2];
            pad = pad.max((kernel - stride).div_ceil(2 * stride));
        }
        radius = (radius + residual + pad).div_ceil(rate);
        stride *= rate;
    }
    Ok(radius)
}

/// Both variants share the generator. Only F0 checkpoints condition each
/// upsample stage with a strided convolution of the NSF source.
pub(crate) fn build_conditioning(
    b: &mut GraphBuilder<'_>,
    config: &RvcConfig,
    input: &str,
    g: &str,
    use_f0: bool,
) -> Result<()> {
    let prefix = "dec.";
    let source = use_f0
        .then(|| nsf::build_source_module(b, config.frame_hop(), config.sr))
        .transpose()?;

    let conv_pre_w = b.add_weight(&format!("{prefix}conv_pre.weight"))?;
    let conv_pre_b = b.add_weight(&format!("{prefix}conv_pre.bias"))?;
    let mut x = b.unique("nsf_x");
    b.conv1d(input, &conv_pre_w, Some(&conv_pre_b), &x, 7, 1, 3, 1);

    if b.has_weight(&format!("{prefix}cond.weight")) {
        let cond_w = b.add_weight(&format!("{prefix}cond.weight"))?;
        let cond_b = if b.has_weight(&format!("{prefix}cond.bias")) {
            Some(b.add_weight(&format!("{prefix}cond.bias"))?)
        } else {
            None
        };
        let g_cond = b.unique("nsf_g_cond");
        b.conv1d(g, &cond_w, cond_b.as_deref(), &g_cond, 1, 1, 0, 1);
        x = b.binary_new("Add", &x, &g_cond, "nsf_x_cond");
    }

    // Frame-major so windows can borrow contiguous slices without repacking.
    b.transpose(&x, "conditioning", vec![0, 2, 1]);
    if let Some(source) = source {
        b.unary("Identity", &source, "source");
    }
    Ok(())
}

pub(crate) fn build_decoder(
    b: &mut GraphBuilder<'_>,
    config: &RvcConfig,
    use_f0: bool,
) -> Result<String> {
    let prefix = "dec.";
    let mut x = b.unique("nsf_x");
    b.transpose("conditioning", &x, vec![0, 2, 1]);
    let num_upsamples = config.upsample_rates.len();
    let num_kernels = config.resblock_kernel_sizes.len();

    for i in 0..num_upsamples {
        let x_act = b.unique("nsf_x_act");
        b.leaky_relu(&x, &x_act, 0.1);

        let up_weight = weight_norm::conv_weight(
            b,
            &format!("{prefix}ups.{i}"),
            &format!("nsf_ups_{i}_weight"),
        )?;
        let up_bias = if b.has_weight(&format!("{prefix}ups.{i}.bias")) {
            Some(b.add_weight(&format!("{prefix}ups.{i}.bias"))?)
        } else {
            None
        };
        let rate = config.upsample_rates[i];
        let kernel_size = config.upsample_kernel_sizes[i];
        // Preserve exactly rate * input_len samples for both even and odd
        // (kernel - stride) differences.
        let difference = kernel_size - rate;
        let padding = difference.div_ceil(2);
        let output_padding = difference % 2;
        let x_up = b.unique("nsf_x_up");
        b.conv_transpose1d(
            &x_act,
            &up_weight,
            up_bias.as_deref(),
            &x_up,
            kernel_size,
            rate,
            padding,
            output_padding,
        );

        // Inject the NSF source through this stage's noise conv. Its stride
        // is the product of the remaining upsample rates so the source (at
        // audio rate) lands on this stage's time resolution.
        let noise_conv_weight = format!("{prefix}noise_convs.{i}.weight");
        if use_f0 {
            let noise_w = b.add_weight(&noise_conv_weight)?;
            let noise_b = if b.has_weight(&format!("{prefix}noise_convs.{i}.bias")) {
                Some(b.add_weight(&format!("{prefix}noise_convs.{i}.bias"))?)
            } else {
                None
            };
            let noise_shape = b.weight_shape(&noise_conv_weight)?;
            let noise_kernel = *noise_shape
                .get(2)
                .ok_or_else(|| anyhow!("noise conv weight is not 3-D"))?;
            let noise_stride: usize = config.upsample_rates[i + 1..].iter().product();
            let noise_padding = noise_kernel
                .checked_sub(noise_stride)
                .ok_or_else(|| anyhow!("noise convolution kernel smaller than stride"))?
                / 2;
            let source_conv = b.unique("nsf_source_conv");
            b.conv1d(
                "source",
                &noise_w,
                noise_b.as_deref(),
                &source_conv,
                noise_kernel,
                noise_stride,
                noise_padding,
                1,
            );
            x = b.binary_new("Add", &x_up, &source_conv, "nsf_x_with_source");
        } else {
            x = x_up;
        }

        x = resblock_average(b, config, &x, prefix, i, num_kernels)?;
    }

    let x_act_final = b.unique("nsf_x_act_final");
    // Both RVC and Applio use functional.leaky_relu's default here (0.01),
    // unlike the 0.1 activations inside the upsampling/residual stack.
    b.leaky_relu(&x, &x_act_final, 0.01);
    let conv_post_w = b.add_weight(&format!("{prefix}conv_post.weight"))?;
    let audio = b.unique("nsf_audio_raw");
    b.conv1d(&x_act_final, &conv_post_w, None, &audio, 7, 1, 3, 1);
    Ok(b.unary_new("Tanh", &audio, "nsf_audio_final"))
}

/// Run this stage's `num_kernels` ResBlocks on `x` and average their sums.
fn resblock_average(
    b: &mut GraphBuilder<'_>,
    config: &RvcConfig,
    x: &str,
    prefix: &str,
    stage: usize,
    num_kernels: usize,
) -> Result<String> {
    let mut xs: Option<String> = None;
    for j in 0..num_kernels {
        let res_idx = stage * num_kernels + j;
        let res_out = build_res_block(b, config, x, &format!("{prefix}resblocks.{res_idx}."), j)?;
        xs = Some(match xs {
            None => res_out,
            Some(acc) => b.binary_new("Add", &acc, &res_out, "xs_acc"),
        });
    }
    let xs = xs.ok_or_else(|| anyhow!("no resblock kernels configured"))?;
    let inv = {
        let n = b.unique("num_kernels_inv");
        b.add_scalar(&n, 1.0 / num_kernels as f32)
    };
    Ok(b.binary_new("Mul", &xs, &inv, "x_avg"))
}

/// ResBlock1: pairs of dilated + undilated convs with residual connections.
fn build_res_block(
    b: &mut GraphBuilder<'_>,
    config: &RvcConfig,
    input: &str,
    prefix: &str,
    kernel_idx: usize,
) -> Result<String> {
    let mut x = input.to_owned();
    let kernel_size = config.resblock_kernel_sizes[kernel_idx];
    let dilations = &config.resblock_dilation_sizes[kernel_idx];

    for (i, &dilation) in dilations.iter().enumerate() {
        let residual = x.clone();

        let x_act1 = b.unique("resblock_act1");
        b.leaky_relu(&x, &x_act1, 0.1);

        let conv1_weight = weight_norm::conv_weight(
            b,
            &format!("{prefix}convs1.{i}"),
            &format!("resblock_conv1_{i}_weight"),
        )?;
        let conv1_bias = if b.has_weight(&format!("{prefix}convs1.{i}.bias")) {
            Some(b.add_weight(&format!("{prefix}convs1.{i}.bias"))?)
        } else {
            None
        };
        let padding = (kernel_size * dilation - dilation) / 2;
        let h = b.unique("resblock_h");
        b.conv1d(
            &x_act1,
            &conv1_weight,
            conv1_bias.as_deref(),
            &h,
            kernel_size,
            1,
            padding,
            dilation,
        );

        let h_act = b.unique("resblock_h_act");
        b.leaky_relu(&h, &h_act, 0.1);

        let conv2_weight = weight_norm::conv_weight(
            b,
            &format!("{prefix}convs2.{i}"),
            &format!("resblock_conv2_{i}_weight"),
        )?;
        let conv2_bias = if b.has_weight(&format!("{prefix}convs2.{i}.bias")) {
            Some(b.add_weight(&format!("{prefix}convs2.{i}.bias"))?)
        } else {
            None
        };
        let padding2 = (kernel_size - 1) / 2;
        let h_conv = b.unique("resblock_h_conv");
        b.conv1d(
            &h_act,
            &conv2_weight,
            conv2_bias.as_deref(),
            &h_conv,
            kernel_size,
            1,
            padding2,
            1,
        );

        x = b.binary_new("Add", &h_conv, &residual, "resblock_x_new");
    }

    Ok(x)
}
