import bevy_pbr::render::{
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::alpha_discard,
};

@if(PREPASS_PIPELINE)
import bevy_pbr::{
    prepass::io::{VertexOutput, FragmentOutput},
    deferred::functions::deferred_output,
};
@else
import bevy_pbr::render::{
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
};

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> cover_params: vec4<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(101)
var cover_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102)
var cover_sampler: sampler;

@fragment
fn fragment(
    in: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);

    // xy = world centre, z = world size, w = enabled. The R8 field already
    // contains the sun/lightning gate; multiply by w so CLOUD_SHADOWS_OFF is
    // exactly identity.
    var shadow = 0.0;
    if (cover_params.w > 0.0) {
        let size = max(cover_params.z, 1.0);
        let uv = (pbr_input.world_position.xz - cover_params.xy) / size + vec2<f32>(0.5);
        shadow = textureSampleLevel(cover_texture, cover_sampler, uv, 0.0).r
            * clamp(cover_params.w, 0.0, 1.0);
    }

    // Clouds cut direct sun much more than ambient; the global overcast factor
    // is already in DirectionalLight.illuminance, so this is relative only.
    pbr_input.directional_shadow_factor *= 1.0 - 0.75 * shadow;
    pbr_input.diffuse_occlusion *= vec3<f32>(1.0 - 0.25 * shadow);

    pbr_input.material.base_color = alpha_discard(
        pbr_input.material.flags,
        pbr_input.material.alpha_cutoff,
        pbr_input.material.base_color
    );

    var out: FragmentOutput;
@if(PREPASS_PIPELINE) {
    out = deferred_output(in, pbr_input);
} @else {
    out.color = apply_pbr_lighting(pbr_input);
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);
}
    return out;
}
