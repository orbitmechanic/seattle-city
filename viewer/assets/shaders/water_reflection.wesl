import bevy_pbr::render::{
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::{alpha_discard, apply_pbr_lighting, main_pass_post_lighting_processing},
    forward_io::{VertexOutput, FragmentOutput},
};
import bevy_pbr::render::mesh_view_bindings::view;

// Water reflection parameters:
//   x = time (s), y = reflection strength, z = ripple scale, w = water level
@group(constants::MATERIAL_BIND_GROUP) @binding(100) var<uniform> params: vec4<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(101) var reflection: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102) var reflection_sampler: sampler;

@fragment
fn fragment(
    in: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);

    // The mirror camera uses the same projection as the main camera, so the
    // reflection texture is sampled at this fragment's screen position.
    // `in.position` is the fragment framebuffer coordinate (top-left origin);
    // normalise by the main viewport, not the clip-space position.
    let uv = in.position.xy / view.viewport.zw;

    let world = pbr_input.world_position.xyz;
    let t = params.x;
    let ripple = vec2<f32>(
        sin(world.x * 0.11 + t * 0.8) + sin(world.z * 0.07 - t * 0.6),
        cos(world.z * 0.09 + t * 0.7) + sin(world.x * 0.05 - t * 0.5),
    ) * params.z;
    let refl_uv = clamp(uv + ripple, vec2<f32>(0.001), vec2<f32>(0.999));
    let reflected = textureSample(reflection, reflection_sampler, refl_uv).rgb;

    // Flat water normal: the reflection strengthens at grazing angles.
    let view_dir = normalize(view.world_position - world);
    let fresnel = pow(1.0 - clamp(dot(vec3<f32>(0.0, 1.0, 0.0), view_dir), 0.0, 1.0), 3.0);
    let mix_factor = clamp(params.y * (0.20 + 0.70 * fresnel), 0.0, 0.85);
    let water = mix(pbr_input.material.base_color.rgb, reflected, mix_factor);
    pbr_input.material.base_color = vec4<f32>(water, 1.0);
    pbr_input.material.base_color = alpha_discard(
        pbr_input.material.flags,
        pbr_input.material.alpha_cutoff,
        pbr_input.material.base_color,
    );

    var out: FragmentOutput;
    out.color = apply_pbr_lighting(pbr_input);
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);
    return out;
}
