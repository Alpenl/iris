// No clock, background animation or external resource loader. The page never
// receives an installation, media handle, file name, account or host object.
const canvas = document.querySelector("canvas");
const statusLine = document.getElementById("status");
const leave = document.getElementById("leave");
const bridge = action => window.webkit.messageHandlers.preview.postMessage(action);

function renderer(vertices) {
    const gl = canvas.getContext("webgl", {alpha: false, antialias: false, depth: true});
    if (!gl) throw new Error("webgl");
    const program = gl.createProgram();
    function attach(kind, code) {
        const shader = gl.createShader(kind);
        gl.shaderSource(shader, code);
        gl.compileShader(shader);
        if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw new Error("shader");
        gl.attachShader(program, shader);
        gl.deleteShader(shader);
    }
    attach(gl.VERTEX_SHADER, [
        "attribute vec3 position;",
        "uniform float angle;",
        "varying vec3 color;",
        "void main() {",
        "  float c = cos(angle), s = sin(angle);",
        "  vec3 p = vec3(c*position.x+s*position.z, position.y, -s*position.x+c*position.z);",
        "  gl_Position = vec4(0.78*p.x, 1.25*(0.93*p.y-0.36*p.z), -0.36*p.y-0.93*p.z, 1.0);",
        "  color = vec3(0.38,0.61,0.72) + position*0.45;",
        "}",
    ].join("\n"));
    attach(gl.FRAGMENT_SHADER, "precision mediump float; varying vec3 color; void main(){gl_FragColor=vec4(color,1.0);}");
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error("program");
    gl.useProgram(program);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, vertices, gl.STATIC_DRAW);
    const location = gl.getAttribLocation(program, "position");
    const angle = gl.getUniformLocation(program, "angle");
    gl.enableVertexAttribArray(location);
    gl.vertexAttribPointer(location, 3, gl.FLOAT, false, 0, 0);
    gl.enable(gl.DEPTH_TEST);
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clearColor(0, 0, 0, 1);
    let degrees = 0;
    return step => {
        degrees = (degrees + step + 360) % 360;
        gl.uniform1f(angle, degrees * Math.PI / 180);
        gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
        gl.drawArrays(gl.TRIANGLES, 0, vertices.length / 3);
        const pixels = new Uint8Array(canvas.width * canvas.height * 4);
        gl.readPixels(0, 0, canvas.width, canvas.height, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
        if (gl.getError() !== gl.NO_ERROR || gl.isContextLost()) throw new Error("graphics");
        statusLine.textContent = "旋转 " + degrees + " 度";
        return pixels;
    };
}

let draw;
let frame;
let returning;
function rotate(step) {
    frame = draw(step);
}
function returnFocus() {
    returning = bridge("return");
}
function key(event) {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    switch (event.key) {
    case "ArrowLeft": rotate(-30); break;
    case "ArrowRight": rotate(30); break;
    case "Tab":
        if (event.shiftKey ? event.target !== canvas : event.target !== leave) return;
        returnFocus();
        break;
    case "Escape": returnFocus(); break;
    default: return;
    }
    event.preventDefault();
}

function prepare() {
    try {
        draw = renderer(decode(Uint8Array.from(atob(payload), c => c.charCodeAt(0))));
        rotate(0);
        document.addEventListener("keydown", key);
        document.getElementById("left").onclick = () => rotate(-30);
        document.getElementById("right").onclick = () => rotate(30);
    } catch {
        statusLine.textContent = "无法加载三维预览，请返回播放器。";
    }
    leave.onclick = returnFocus;
}
prepare();

async function exercise(boundary) {
    if (!frame || !await bridge("active") || await bridge("unexpected")) return "unavailable";
    canvas.focus();
    if (document.activeElement !== canvas) return "focus";
    const before = frame;
    const press = (node, key, shiftKey = false) => node.dispatchEvent(new KeyboardEvent(
        "keydown", {key, shiftKey, cancelable: true, bubbles: true}));
    if (press(canvas, "ArrowRight")) return "keyboard";
    let initial = 0, rotated = 0, changed = 0;
    for (let i = 0; i < frame.length; i += 4) {
        initial += before[i + 1] !== 0;
        rotated += frame[i + 1] !== 0;
        changed += before[i + 1] !== frame[i + 1];
    }
    if (Math.min(initial, rotated, changed) < 500) return "pixels";
    // This scheme is registered only to count unexpected loads. No network
    // or file URL is used, including in the negative test.
    const denied = await new Promise(resolve => {
        const image = new Image();
        image.onload = () => resolve(false);
        image.onerror = () => resolve(true);
        image.src = "iris-blocked://outside.invalid/texture.png";
    });
    if (!denied) return "texture";
    const link = document.createElement("a");
    link.href = "iris-blocked://outside.invalid/link";
    link.click();
    const edge = boundary === "tab" ? leave : canvas;
    edge.focus();
    if (document.activeElement !== edge ||
        press(edge, boundary === "escape" ? "Escape" : "Tab", boundary === "backtab") ||
        !await returning) return "return";
    return boundary;
}

// Ask WebGL itself to lose the context. A missing extension or a missing
// browser event is a failed investigation, never a synthetic success.
function requestContextLoss() {
    const loss = canvas.getContext("webgl")?.getExtension("WEBGL_lose_context");
    if (!loss) return false;
    return new Promise(resolve => {
        canvas.addEventListener("webglcontextlost", event => resolve(event.isTrusted), {once: true});
        loss.loseContext();
    });
}
