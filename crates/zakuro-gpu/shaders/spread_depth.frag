#version 450

// a depth buffer's depths into every sample of its multisampled image
layout(set = 0, binding = 0) uniform sampler2D source;

void main() {
    gl_FragDepth = texelFetch(source, ivec2(gl_FragCoord.xy), 0).x;
}
