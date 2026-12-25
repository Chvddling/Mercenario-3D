#version 450

// one bit of a depth buffer's stencil, a draw each, the stencil op writing the bit where this keeps the pixel
layout(set = 0, binding = 0) uniform usampler2D source;
layout(push_constant) uniform Bit {
    uint bit;
};

void main() {
    if ((texelFetch(source, ivec2(gl_FragCoord.xy), 0).x & bit) == 0u) {
        discard;
    }
}
