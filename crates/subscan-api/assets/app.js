(function () {
    "use strict";

    var still = window.matchMedia("(prefers-reduced-motion: reduce)");
    var app = document.getElementById("app");
    var OUT = "cubic-bezier(0.16, 1, 0.3, 1)";
    document.documentElement.classList.add("js");
    app.classList.add("first");

    // A critically damped spring, sampled. It starts with speed, as if already
    // moving when the page changed, and never overshoots.
    var SPRING = (function () {
        var steps = [];
        for (var i = 0; i <= 40; i++) {
            var t = i / 40 * 8;
            steps.push((1 - Math.exp(-t) * (1 + 0.25 * t)).toFixed(4));
        }
        steps[40] = "1";
        var easing = "linear(" + steps.join(",") + ")";
        return window.CSS && CSS.supports("transition-timing-function", easing) ? easing : OUT;
    })();

    function $(id) { return document.getElementById(id); }

    /* ── moving between pages without a reload ── */
    var here = location.pathname + location.search;
    var journey = 0;
    var loading = null;
    var pending = false;
    var build = version(document);

    // An open tab must not put a newer page into older styles and scripts.
    function version(doc) {
        var script = doc.querySelector('script[src*="app.js"]');
        return script && script.getAttribute("src");
    }

    function ours(url) {
        return url.origin === location.origin && /^\/(search|app|docs)?$/.test(url.pathname);
    }

    function leave() {
        if (still.matches) return Promise.resolve();
        var main = $("main");
        return main.animate(
            [{ opacity: 1 }, { opacity: 0 }],
            { duration: 140, easing: "cubic-bezier(0.3, 0, 0.7, 0.6)", fill: "forwards" }
        ).finished.catch(function () {});
    }

    function arrive(from) {
        if (still.matches) return;
        var form = $("search-form");
        if (from && form) {
            var to = form.getBoundingClientRect();
            form.animate(
                [
                    { width: from.width + "px", height: from.height + "px", transform: "translate(" + (from.left - to.left) + "px," + (from.top - to.top) + "px)" },
                    { width: to.width + "px", height: to.height + "px", transform: "none" }
                ],
                { duration: 720, easing: SPRING }
            );
        }
        var parts = document.querySelectorAll(".hero h1, .hero p, .lost h1, .lost p, .results-meta, .home-app, .notice, .toc, .prose, .pagination");
        Array.prototype.forEach.call(parts, function (part, i) {
            part.animate(
                [{ opacity: 0, transform: "translateY(18px)" }, { opacity: 1, transform: "none" }],
                { duration: 700, delay: 60 + i * 50, easing: OUT, fill: "backwards" }
            );
        });
        // The names on screen come in as one wave from the top left.
        var width = window.innerWidth, height = window.innerHeight;
        var rows = Array.prototype.map.call(document.querySelectorAll("ul.names li"), function (row) {
            return { row: row, box: row.getBoundingClientRect() };
        });
        rows.forEach(function (it) {
            if (it.box.top > height || it.box.bottom < 0) return;
            it.row.animate(
                [{ opacity: 0, transform: "translateY(18px)" }, { opacity: 1, transform: "none" }],
                { duration: 620, delay: 110 + it.box.left / width * 130 + it.box.top / height * 170, easing: OUT, fill: "backwards" }
            );
        });
    }

    function go(href, back) {
        var turn = ++journey;
        pending = true;
        if (loading) loading.abort();
        loading = new AbortController();
        // The page stays put until the next one is here.
        document.body.classList.add("busy");

        fetch(href, { signal: loading.signal, headers: { Accept: "text/html" } }).then(function (res) {
            return res.text().then(function (html) { return { html: html, url: res.url || href }; });
        }).then(function (page) {
            return turn === journey ? leave().then(function () { return page; }) : page;
        }).then(function (page) {
            if (turn !== journey) return;
            var next = new DOMParser().parseFromString(page.html, "text/html");
            var fresh = next.getElementById("app");
            if (!fresh || version(next) !== build) throw new Error("not one of our pages");
            var url = new URL(page.url, location.href);
            url.hash = new URL(href, location.href).hash;
            if (!back) {
                history.replaceState({ y: window.scrollY }, "");
                history[url.href === location.href ? "replaceState" : "pushState"]({ y: 0 }, "", url.href);
            }
            pending = false;
            here = location.pathname + location.search;
            var form = $("search-form");
            var from = form && (form.querySelector("input")).getBoundingClientRect();
            document.title = next.title;
            document.body.className = next.body.className; // also ends "busy"
            app.className = "";
            app.replaceChildren.apply(app, Array.prototype.slice.call(fresh.childNodes));
            start();
            window.scrollTo(0, back ? back.y || 0 : 0);
            var part = !back && url.hash && $(url.hash.slice(1));
            if (part) part.scrollIntoView();
            arrive(from);
            // Keyboard and screen reader users continue from the new page.
            var main = $("main");
            var input = $("apex-input");
            if (onCover() && window.matchMedia("(pointer: fine)").matches) input.focus({ preventScroll: true });
            else { main.tabIndex = -1; main.style.outline = "none"; main.focus({ preventScroll: true }); }
        }).catch(function (err) {
            if (err.name !== "AbortError" && turn === journey) location.href = href;
        });
    }

    document.addEventListener("click", function (e) {
        var link = e.target.closest && e.target.closest("a[href]");
        if (!link || e.defaultPrevented || e.button || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || link.target) return;
        var url = new URL(link.href);
        if (!ours(url) || (url.hash && url.pathname + url.search === here)) return;
        e.preventDefault();
        go(url.href);
    });

    document.addEventListener("submit", function (e) {
        if (e.target.id !== "search-form") return;
        e.preventDefault();
        go("/search?q=" + encodeURIComponent($("apex-input").value.trim()));
    });

    window.addEventListener("popstate", function (e) {
        if (pending || location.pathname + location.search !== here) go(location.href, e.state || {});
    });

    // Keep each entry's place, so Back and Forward both return to it.
    var settle = null;
    window.addEventListener("scroll", function () {
        clearTimeout(settle);
        settle = setTimeout(function () {
            if (!pending && location.pathname + location.search === here) history.replaceState({ y: window.scrollY }, "");
        }, 150);
    }, { passive: true });

    function onCover() { return document.body.classList.contains("cover"); }

    var paused = still.matches;

    /* ── saved domains ── they live in this browser, nowhere else ── */
    var KEY = "subscan";

    function read() {
        var kept = {};
        try { kept = JSON.parse(localStorage.getItem(KEY)) || {}; } catch (err) { /* private mode */ }
        return { saved: kept.saved || [], recent: kept.recent || [] };
    }
    function keep(all) { try { localStorage.setItem(KEY, JSON.stringify(all)); } catch (err) { /* private mode */ } }
    function without(list, apex) { return list.filter(function (d) { return d.apex !== apex; }); }

    function line(d, open) {
        var li = document.createElement("li"), a = document.createElement("a"), name = document.createElement("span"), total = document.createElement("small");
        a.href = "/search?q=" + encodeURIComponent(d.apex);
        var tile = document.createElement("i");
        tile.className = "tile";
        badge(tile, d.apex);
        a.append(tile);
        name.textContent = d.apex;
        total.textContent = d.total;
        a.append(name, total);
        if (d.apex === open) a.setAttribute("aria-current", "page");
        li.dataset.apex = d.apex;
        li.append(a);
        return li;
    }

    // The site's own icon, over its first letter until it loads. A site without
    // one gets a 16px placeholder back, so anything that small keeps the letter.
    function badge(tile, apex) {
        tile.dataset.tile = apex;
        tile.classList.remove("icon-on");
        tile.textContent = apex.charAt(0).toUpperCase();
        var img = new Image();
        img.alt = "";
        img.referrerPolicy = "no-referrer";
        img.onload = function () {
            if (img.naturalWidth <= 16 || tile.dataset.tile !== apex) return;
            tile.replaceChildren(img);
            tile.classList.add("icon-on");
        };
        img.src = "https://www.google.com/s2/favicons?sz=64&domain=" + encodeURIComponent(apex);
    }

    // Rows that join or leave a list change its height smoothly.
    function fill(id, list, open, moving) {
        var ul = $(id), box = $(id + "-box");
        var had = Array.from(ul.children).map(function (li) { return li.dataset.apex; });
        var now = list.map(function (d) { return d.apex; });
        var rows = list.map(function (d) { return line(d, open); });
        var from = box.hidden ? 0 : box.offsetHeight;
        ul.replaceChildren.apply(ul, rows);
        box.hidden = !list.length;
        if (!moving || still.matches || had.join() === now.join()) return;
        box.style.overflow = "hidden";
        box.animate([{ height: from + "px" }, { height: box.offsetHeight + "px" }], { duration: 460, easing: SPRING }).onfinish = function () { box.style.overflow = ""; };
        rows.forEach(function (li) {
            if (had.indexOf(li.dataset.apex) < 0) li.animate([{ opacity: 0, transform: "translateX(-10px)" }, { opacity: 1, transform: "none" }], { duration: 460, easing: OUT });
        });
    }

    function desk() {
        if (!$("saved")) return;
        var star = $("star"), open = star && star.dataset.apex, all = read();
        if (star && star.dataset.total !== "0") {
            var here = { apex: open, total: star.dataset.total };
            all.recent = [here].concat(without(all.recent, open)).slice(0, 6);
            all.saved.forEach(function (d) { if (d.apex === open) d.total = here.total; });
            keep(all);
        }
        function side(moving) {
            fill("saved", all.saved, open, moving);
            fill("recent", all.saved.reduce(function (list, d) { return without(list, d.apex); }, all.recent), open, moving);
        }
        side(false);
        if ($("shelf") && all.saved.length) {
            $("shelf-note").hidden = true;
            all.saved.forEach(function (d) {
                var li = line(d), a = li.firstElementChild, name = document.createElement("b");
                name.textContent = d.apex;
                a.children[1].replaceWith(name);
                a.lastElementChild.textContent = d.total + " subdomains";
                $("shelf").append(li);
            });
        }
        if (!star) return;
        function face() {
            var on = all.saved.some(function (d) { return d.apex === open; });
            star.setAttribute("aria-pressed", on);
            star.lastElementChild.textContent = on ? "Saved" : "Save";
            return on;
        }
        face();
        star.hidden = false;
        star.addEventListener("click", function () {
            all = read();
            var had = all.saved.some(function (d) { return d.apex === open; });
            all.saved = had ? without(all.saved, open) : all.saved.concat([{ apex: open, total: star.dataset.total }]);
            keep(all);
            if (face() && !still.matches) star.firstElementChild.animate([{ transform: "translateY(-5px)" }, { transform: "none" }], { duration: 380, easing: OUT });
            side(true);
        });
    }

    document.addEventListener("input", function (e) {
        if (e.target.id !== "filter") return;
        var q = e.target.value.trim().toLowerCase();
        document.querySelectorAll("ul.names li").forEach(function (li) {
            li.hidden = li.querySelector("b").textContent.toLowerCase().indexOf(q) < 0;
        });
    });

    document.addEventListener("keydown", function (e) {
        if (e.key !== "/" || e.ctrlKey || e.metaKey || e.altKey || /^(INPUT|TEXTAREA)$/.test(e.target.tagName) || !$("apex-input")) return;
        e.preventDefault();
        $("apex-input").select();
    });

    // Runs for every page, first load or not.
    function start() {
        document.querySelectorAll("[data-tile]").forEach(function (t) { badge(t, t.dataset.tile); });
        glide();
        var button = $("motion");
        stage();
        clock();
        race();
        desk();
        if (button) {
            var face = function () {
                button.innerHTML = '<svg class="i" aria-hidden="true"><use href="#i-' + (paused ? "play" : "pause") + '"/></svg>';
                button.setAttribute("aria-label", paused ? "Play motion" : "Pause motion");
            };
            face();
           
            button.hidden = false;
            button.addEventListener("click", function () { paused = !paused; face(); roll(); });
        }

        dress();

        menu($("export"));
        var copyBtn = $("copy-all");
        if (copyBtn) {
            copier(copyBtn, function () {
                return Array.prototype.map.call(document.querySelectorAll("ul.names li:not([hidden]) .hostname"), function (el) {
                    return el.textContent.trim();
                }).join("\n");
            });
        }
    }

    /* ── code blocks ── */
    // First match wins, left to right. The text itself never changes, so what
    // is copied is what was written.
    var SHELL = /(^#.*$)|((?:^|(?<=^export ))[A-Z_]+(?==))|(^[a-z]+|(?<=^[A-Z_]+=\S+ )[a-z]+)|((?<=\s)-{1,2}[\w-]+)|((?<=[?&])\w+(?==))|(https?:\/\/[^\s"?]+|"|(?<==)[^\s"&]+)|((?<=\s)\d+\b)|([?&=])/gm;
    var JSONISH = /("[^"]*"(?=\s*:))|("[^"]*")|(\b\d+\b)|([{}\[\],:])/g;
    var GRAMMAR = {
        sh: [SHELL, ["note", "key", "cmd", "flag", "key", "str", "num", "dim"]],
        json: [JSONISH, ["key", "str", "num", "dim"]],
        sse: [/(^\w+(?=:))|("[^"]*"(?=\s*:))|("[^"]*")|([{}:])/gm, ["flag", "key", "str", "dim"]]
    };

    function token(kind, text) {
        var span = document.createElement("span");
        span.className = "t-" + kind;
        span.textContent = text;
        return span;
    }

    function paint(code, lang) {
        var grammar = GRAMMAR[lang];
        if (!grammar) return;
        var out = document.createDocumentFragment();
        code.textContent.split("\n").forEach(function (line, n) {
            if (n) out.append("\n");
            if (lang === "sh" && line && line[0] !== "#") out.append(token("prompt", ""));
            var end = 0;
            Array.from(line.matchAll(grammar[0])).forEach(function (m) {
                out.append(line.slice(end, m.index), token(grammar[1][m.slice(1).findIndex(Boolean)], m[0]));
                end = m.index + m[0].length;
            });
            out.append(line.slice(end));
        });
        code.replaceChildren(out);
    }

    // Fill in this server's address, so the examples run as copied.
    function dress() {
        document.querySelectorAll(".code").forEach(function (block) {
            block.querySelectorAll("pre").forEach(function (pre) {
                var code = pre.firstElementChild;
                code.textContent = code.textContent.replace(/https:\/\/YOUR-SERVER/g, location.origin);
                paint(code, pre.dataset.lang);
            });
            var copy = document.createElement("button");
            copy.type = "button";
            copy.textContent = "Copy";
            block.querySelector("figcaption").append(copy);
            copier(copy, function () { return block.querySelector("code").textContent; });
        });
    }

    /* ── the scene ── the Earth at night and the app, moving with the page ── */
    // Per stop. The app: centre, width (shares of the viewport), lean, turn,
    // roll in degrees. The Earth: centre, top edge, size, brightness.
    // Then how far to dim the rest of the screen, the part to light, and which
    // of the two pictures the screen shows.
    var SAVED = [0, 0.15, 0.2, 0.365], TOOLS = [0.632, 0.2, 0.972, 0.275];
    var WIDE = {
        hero: [0.5, 1.0, 0.66, -13, 0, 0, 0.5, 0.43, 1, 1, 0].concat(SAVED, 0),
        speed: [0.68, 0.53, 0.56, -2, -4, 0, 1.0, 0.2, 0.9, 0.9, 0].concat(SAVED, 0),
        save: [0.8, 0.6, 0.74, -2, -3, 0, 1.02, 0.14, 0.95, 0.9, 1].concat(SAVED, 0),
        export: [0.67, 0.6, 0.62, -2, -4, 0, 1.0, 0.2, 1, 0.9, 1].concat(TOOLS, 0),
        compare: [0.62, -0.6, 0.6, 4, -2, 0, 0.9, 0.4, 1.1, 0.7, 0].concat(TOOLS, 1),
        use: [0.68, 0.53, 0.56, -2, -4, 0, 1.0, 0.2, 0.9, 0.9, 0].concat(TOOLS, 1),
        end: [0.5, 0.72, 0.44, -7, 0, 0, 0.5, 0.36, 1.1, 1, 0].concat(TOOLS, 0)
    };
    var TALL = {
        hero: [0.5, 0.86, 0.94, -10, 0, 0, 0.5, 0.46, 0.9, 1, 0].concat(SAVED, 0),
        speed: [0.5, 0.8, 0.94, -2, -3, 0, 0.6, 0.42, 0.9, 0.9, 0].concat(SAVED, 0),
        save: [0.86, 0.72, 1.7, -2, -2, 0, 0.6, 0.38, 0.9, 0.9, 1].concat(SAVED, 0),
        export: [0.14, 0.72, 1.7, -2, -2, 0, 0.6, 0.4, 0.9, 0.9, 1].concat(TOOLS, 0),
        compare: [0.5, -0.5, 1, 4, 0, 0, 0.5, 0.5, 1, 0.6, 0].concat(TOOLS, 1),
        use: [0.5, 0.66, 0.94, -2, -3, 0, 0.6, 0.42, 0.9, 0.9, 0].concat(TOOLS, 1),
        end: [0.5, 0.68, 0.9, -7, 0, 0, 0.5, 0.4, 0.9, 1, 0].concat(TOOLS, 0)
    };
    var scene = null;

    var EARTH_V = "#version 300 es\nin vec3 p;void main(){gl_Position=vec4(p.xy,0.,1.);}";
    // One sphere, worked out per pixel. The map covers 75 north to 25 south.
    var EARTH_F = "#version 300 es\nprecision highp float;uniform sampler2D map;uniform vec2 mid;uniform float radius,lon,light;out vec4 c;" +
        "void main(){vec2 q=(gl_FragCoord.xy-mid)/radius;float r=length(q),px=1./radius;vec3 col=vec3(0.);" +
        "vec2 s=q/max(r,1e-4)*min(r,.99995);float z=sqrt(1.-dot(s,s));" +
        "const float ct=.8139,st=-.5810;vec3 n=vec3(s.x,s.y*ct+z*st,z*ct-s.y*st);" +
        "float u=atan(n.x,n.z)/6.2831853+lon,v=(75.-degrees(asin(clamp(n.y,-1.,1.))))/100.;" +
        "vec2 a=vec2(dFdx(u),dFdy(u));a-=round(a);" +
        "float l=v<0.||v>1.?0.:textureGrad(map,vec2(u,v),vec2(a.x,dFdx(v)),vec2(a.y,dFdy(v))).r;" +
        // Lights are brightest near the horizon and sink into the dark below it.
        "float inside=smoothstep(px,-px,r-1.),near=smoothstep(0.,.16,z)*(1.-smoothstep(.45,.86,z));" +
        "col+=mix(vec3(.78,.46,.2),vec3(1.,.92,.78),smoothstep(.1,.8,l))*l*1.9*inside*near;" +
        "vec3 air=vec3(.36,.56,1.);" +
        "col+=air*(pow(1.-z,4.)*.62+pow(1.-z,1.6)*.05)*inside;" +
        "float h=max(r-1.,0.);col+=(air*exp(-h*34.)*.5+vec3(.75,.86,1.)*exp(-h*260.)*.35+air*exp(-h*7.)*.07)*(1.-inside);" +
        "float g=fract(52.9829189*fract(dot(gl_FragCoord.xy,vec2(.06711056,.00583715))));" +
        "c=vec4(col*light+(g-.5)/160.,1.);}";
    var APP_V = "#version 300 es\nin vec3 p,t;uniform mat3 turn;uniform vec2 at,view;uniform float unit;out vec3 T;" +
        "void main(){vec3 P=turn*p;T=t;float w=1.-P.z/30.;vec2 s=(at+P.xy*vec2(1.,-1.)*unit/w)/view*2.-1.;gl_Position=vec4(s.x*w,-s.y*w,-P.z*.02*w,w);}";
    var APP_F = "#version 300 es\nprecision highp float;in vec3 T;uniform sampler2D shot,other;uniform float dim,which;uniform vec4 lit;out vec4 c;" +
        "void main(){vec3 col;" +
        "if(T.z>.5){col=mix(texture(shot,T.xy).rgb,texture(other,T.xy).rgb,which)*1.08+vec3(.018,.02,.026);vec2 q=max(lit.xy-T.xy,T.xy-lit.zw);q.x*=1.78;" +
        "col*=1.-.5*dim*smoothstep(-.005,.06,max(q.x,q.y));}" +
        "else col=vec3(.018,.02,.026);" +
        "c=vec4(col,1.);}";

    // A rounded plate: screen, bezel, rounded edge, side, rounded edge, back.
    function plate() {
        var W = 8.14, H = 4.64, R = 0.66, D = 0.4, B = 0.09, points = [], index = [], ring = 0;
        var outline = [];
        [[1, 1, 0], [-1, 1, 90], [-1, -1, 180], [1, -1, 270]].forEach(function (k) {
            for (var i = 0; i <= 14; i++) {
                var a = (k[2] + 90 * i / 14) * Math.PI / 180;
                outline.push([k[0] * (W - R), k[1] * (H - R), Math.cos(a), Math.sin(a)]);
            }
        });
        var n = outline.length;
        function loop(inset, z, tilt, screen) {
            outline.forEach(function (o) {
                var x = o[0] + o[2] * (R - inset), y = o[1] + o[3] * (R - inset), c = Math.cos(tilt), s = Math.sin(tilt);
                points.push(x, y, z, o[2] * c, o[3] * c, s, screen ? x / 16 + 0.5 : 0, screen ? 0.5 - y / 9 : 0, screen ? 1 : 0);
            });
            return ring++;
        }
        function join(a, b) {
            for (var i = 0; i < n; i++) {
                var j = (i + 1) % n;
                index.push(a * n + i, b * n + i, b * n + j, a * n + i, b * n + j, a * n + j);
            }
        }
        function fill(a) { for (var i = 1; i < n - 1; i++) index.push(a * n, a * n + i, a * n + i + 1); }
        var up = Math.PI / 2;
        fill(loop(0.14, 0, up, true));
        var last = loop(0.14, 0, up);
        for (var i = 0; i <= 6; i++) {
            var t = up * (1 - i / 6), next = loop(B * (1 - Math.cos(t)), -B * (1 - Math.sin(t)), t);
            join(last, next);
            last = next;
        }
        for (i = 0; i <= 6; i++) {
            t = -up * i / 6;
            next = loop(B * (1 - Math.cos(t)), -D + B * (1 + Math.sin(t)), t);
            join(last, next);
            last = next;
        }
        fill(last);
        return { points: new Float32Array(points), index: new Uint16Array(index) };
    }

    function program(gl, vertex, fragment) {
        var it = gl.createProgram();
        [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment]].forEach(function (k) {
            var x = gl.createShader(k[0]);
            gl.shaderSource(x, k[1]);
            gl.compileShader(x);
            gl.attachShader(it, x);
        });
        gl.linkProgram(it);
        return gl.getProgramParameter(it, gl.LINK_STATUS) ? it : null;
    }

    function picture(gl, unit, url, small, done) {
        fetch(url).then(function (res) { return res.blob(); }).then(function (blob) {
            return createImageBitmap(blob, small ? { resizeWidth: 4096, resizeQuality: "high" } : {});
        }).then(function (map) {
            if (gl.isContextLost()) return;
            var flat = unit === 0, sharp = gl.getExtension("EXT_texture_filter_anisotropic");
            gl.activeTexture(gl.TEXTURE0 + unit);
            gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
            gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
            if (flat) gl.texImage2D(gl.TEXTURE_2D, 0, gl.R8, gl.RED, gl.UNSIGNED_BYTE, map);
            else gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, map);
            map.close();
            gl.generateMipmap(gl.TEXTURE_2D);
            gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, flat ? gl.REPEAT : gl.CLAMP_TO_EDGE);
            gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
            gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
            if (sharp) gl.texParameterf(gl.TEXTURE_2D, sharp.TEXTURE_MAX_ANISOTROPY_EXT, Math.min(8, gl.getParameter(sharp.MAX_TEXTURE_MAX_ANISOTROPY_EXT)));
            done();
        }).catch(function () { /* the page is complete without it */ });
    }

    function stage() {
        var el = $("scene");
        scene = null;
        if (!el || !window.createImageBitmap) return;
        var gl = el.getContext("webgl2", { alpha: false, antialias: true, powerPreference: "high-performance" });
        var sky = gl && program(gl, EARTH_V, EARTH_F), app = gl && program(gl, APP_V, APP_F);
        if (!sky || !app) return;
        var shape = plate(), me = scene = {
            el: el, gl: gl, sky: sky, app: app, count: shape.index.length, at: {}, stops: null, now: null, v: null,
            lon: 0.535, speed: 0, x: 0, y: 0, px: 0, py: 0, rise: still.matches ? 1 : 0, glow: still.matches ? 1 : 0,
            earth: false, shot: false, last: 0, on: false, scale: Math.min(window.devicePixelRatio || 1, 1.5), slow: 0
        };
        function wire(use, data, index) {
            var array = gl.createVertexArray();
            gl.bindVertexArray(array);
            gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
            gl.bufferData(gl.ARRAY_BUFFER, data, gl.STATIC_DRAW);
            if (index) {
                gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, gl.createBuffer());
                gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, index, gl.STATIC_DRAW);
            }
            ["p", "n", "t"].forEach(function (name, i) {
                var k = gl.getAttribLocation(use, name);
                if (k < 0) return;
                gl.enableVertexAttribArray(k);
                gl.vertexAttribPointer(k, 3, gl.FLOAT, false, index ? 36 : 12, i * 12);
            });
            return array;
        }
        me.flat = wire(sky, new Float32Array([-1, -1, 0, 3, -1, 0, -1, 3, 0]));
        me.solid = wire(app, shape.points, shape.index);
        ["map", "mid", "radius", "lon", "light"].forEach(function (n) { me.at[n] = gl.getUniformLocation(sky, n); });
        ["shot", "other", "which", "turn", "at", "view", "unit", "dim", "lit"].forEach(function (n) { me.at[n] = gl.getUniformLocation(app, n); });
        gl.useProgram(app);
        gl.uniform1i(me.at.shot, 1);
        gl.uniform1i(me.at.other, 2);
        var small = gl.getParameter(gl.MAX_TEXTURE_SIZE) < 8192 || window.innerWidth < 700;
        picture(gl, 0, "/assets/earth.jpg?v=2", small, function () { me.earth = true; roll(); });
        picture(gl, 1, "/assets/app.webp?v=2", false, function () { me.shot = true; roll(); });
        picture(gl, 2, "/assets/tools.webp?v=1", false, function () { roll(); });
        // Sections change height with the window, the fonts and the tabs.
        new ResizeObserver(function () { me.stops = null; roll(); }).observe(document.body);
    }

    function measure() {
        var set = window.innerWidth > 900 ? WIDE : TALL, half = window.innerHeight / 2;
        var end = document.documentElement.scrollHeight - window.innerHeight;
        return Array.from(document.querySelectorAll("[data-stop]")).map(function (el, i, all) {
            var box = el.getBoundingClientRect();
            return { y: i === 0 ? 0 : i === all.length - 1 ? end : box.top + window.scrollY + box.height / 2 - half, pose: set[el.dataset.stop] };
        });
    }

    // Always between two stops, always moving a little; slowest at each stop.
    function wanted(me) {
        var stops = me.stops = me.stops || measure(), y = window.scrollY, i = 0;
        while (i < stops.length - 2 && y > stops[i + 1].y) i++;
        var a = stops[i], b = stops[i + 1], t = Math.max(0, Math.min(1, (y - a.y) / Math.max(1, b.y - a.y)));
        t = t * 0.12 + t * t * (3 - 2 * t) * 0.88;
        return a.pose.map(function (v, k) { return v + (b.pose[k] - v) * t; });
    }

    function roll() {
        if (!scene || scene.on || !(scene.earth || scene.shot)) return;
        var me = scene;
        me.on = true;
        me.last = performance.now();
        requestAnimationFrame(function step(now) {
            if (scene !== me || !me.el.isConnected) {
                var lose = me.gl.getExtension("WEBGL_lose_context");
                if (lose) lose.loseContext();
                return;
            }
            var real = Math.max(0, now - me.last) / 1000, dt = Math.min(0.05, real), to = wanted(me), left = 0, w = 6.5;
            me.last = now;
            if (!me.now || still.matches) { me.now = to; me.v = to.map(function () { return 0; }); }
            else {
                // Critically damped springs: wheel steps come out as one glide.
                var e = Math.exp(-w * dt);
                me.now = me.now.map(function (x, k) {
                    var d = x - to[k], j = me.v[k] + w * d;
                    me.v[k] = (me.v[k] - w * j * dt) * e;
                    left = Math.max(left, Math.abs(d) / (k > 2 && k < 6 ? 60 : 1));
                    return to[k] + (d + j * dt) * e;
                });
            }
            var ease = 1 - Math.exp(-4 * dt);
            me.x += (me.px - me.x) * ease;
            me.y += (me.py - me.y) * ease;
            if (me.earth) me.glow = Math.min(1, me.glow + real / 1.4);
            if (me.shot) me.rise = Math.min(1, me.rise + real / 1.5);
            me.speed += ((paused ? 0 : 0.0016) - me.speed) * ease;
            me.lon = (me.lon + me.speed * dt) % 1;
            // A slower graphics card gets fewer pixels, not fewer frames.
            me.slow = real > 0.024 && real < 0.5 ? me.slow + 1 : Math.max(0, me.slow - 0.5);
            if (me.slow > 14 && me.scale > 0.75) { me.scale = Math.max(0.75, me.scale - 0.25); me.slow = 0; }
            draw(me);
            me.on = !paused || me.speed > 0.00002 || left > 0.0003 || me.rise < 1 || me.glow < 1 || Math.abs(me.px - me.x) + Math.abs(me.py - me.y) > 0.003;
            if (me.on) requestAnimationFrame(step);
        });
    }

    function draw(me) {
        var gl = me.gl, p = me.now, w = me.el.clientWidth, h = me.el.clientHeight, k = me.scale;
        if (me.el.width !== Math.round(w * k) || me.el.height !== Math.round(h * k)) {
            me.el.width = Math.round(w * k);
            me.el.height = Math.round(h * k);
            gl.viewport(0, 0, me.el.width, me.el.height);
        }
        var glow = me.glow * me.glow * (3 - 2 * me.glow), up = Math.pow(1 - me.rise, 4), rad = Math.PI / 180;
        gl.disable(gl.DEPTH_TEST);
        gl.useProgram(me.sky);
        gl.bindVertexArray(me.flat);
        var size = (w * 0.62 + h * 0.55) * p[8];
        gl.uniform2f(me.at.mid, (p[6] - me.x * 0.006) * w * k, (h - (p[7] + (1 - glow) * 0.08) * h - size) * k);
        gl.uniform1f(me.at.radius, size * k);
        gl.uniform1f(me.at.lon, me.lon);
        gl.uniform1f(me.at.light, me.earth ? p[9] * glow : 0);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        if (!me.shot || p[1] < -0.55 || p[1] > 1.65) return;

        var a = (p[3] + me.y * 2 - up * 12) * rad, b = (p[4] + me.x * 2.5) * rad, c = p[5] * rad;
        var ca = Math.cos(a), sa = Math.sin(a), cb = Math.cos(b), sb = Math.sin(b), cc = Math.cos(c), sc = Math.sin(c);
        gl.enable(gl.DEPTH_TEST);
        gl.clear(gl.DEPTH_BUFFER_BIT);
        gl.useProgram(me.app);
        gl.bindVertexArray(me.solid);
        // Roll, then turn, then lean; column by column.
        gl.uniformMatrix3fv(me.at.turn, false, [
            cb * cc, ca * sc + sa * sb * cc, sa * sc - ca * sb * cc,
            -cb * sc, ca * cc - sa * sb * sc, sa * cc + ca * sb * sc,
            sb, -sa * cb, ca * cb]);
        gl.uniform2f(me.at.at, p[0] * w, (p[1] + up * 0.7) * h);
        gl.uniform2f(me.at.view, w, h);
        gl.uniform1f(me.at.unit, p[2] * Math.min(w, 1760) / 16);
        gl.uniform1f(me.at.dim, p[10]);
        // Swapped late on the way out, so the change happens off the screen.
        gl.uniform1f(me.at.which, Math.max(0, Math.min(1, (p[15] - 0.8) / 0.2)));
        gl.uniform4f(me.at.lit, p[11], p[12], p[13], p[14]);
        gl.drawElements(gl.TRIANGLES, me.count, gl.UNSIGNED_SHORT, 0);
    }

    window.addEventListener("scroll", roll, { passive: true });
    window.addEventListener("pointermove", function (e) {
        if (!scene || e.pointerType !== "mouse" || paused) return;
        scene.px = e.clientX / window.innerWidth * 2 - 1;
        scene.py = e.clientY / window.innerHeight * 2 - 1;
        roll();
    }, { passive: true });

    // The number runs down to its value the first time it is seen.
    function clock() {
        var out = $("micro");
        if (!out || still.matches || !window.IntersectionObserver) return;
        new IntersectionObserver(function (all, seen) {
            if (!all[0].isIntersecting) return;
            seen.disconnect();
            var began = performance.now();
            requestAnimationFrame(function count(now) {
                var t = Math.min(1, Math.max(0, now - began) / 1100);
                out.textContent = Math.round(17 + 982 * Math.pow(1 - t, 5));
                if (t < 1) requestAnimationFrame(count);
            });
        }, { threshold: 0.6 }).observe(out);
    }

    /* ── the comparison ── a race, about four times faster than real life, run again
       each time it comes into view ── */
    function race() {
        var card = $("race");
        if (!card || still.matches || !window.IntersectionObserver) return;
        var rows = Array.prototype.map.call(card.querySelectorAll("li[data-ms]"), function (li) {
            var out = li.querySelector("output");
            return { li: li, out: out, ms: +li.dataset.ms, end: out.textContent };
        });
        var longest = Math.max.apply(null, rows.map(function (r) { return r.ms; }));
        var frame = 0;
        function show(spent) {
            rows.forEach(function (r) {
                var ms = Math.min(spent, r.ms);
                r.li.style.setProperty("--part", ms / longest);
                r.out.textContent = ms === r.ms ? r.end : (ms / 1000).toFixed(2) + " s";
            });
        }
        new IntersectionObserver(function (all) {
            var seen = all[all.length - 1].intersectionRatio;
            if (seen > 0 && seen < 0.55) return;
            cancelAnimationFrame(frame);
            show(0);
            if (!seen) return;
            var began = performance.now() + 250;
            var speed = longest / 2600;
            frame = requestAnimationFrame(function step(now) {
                show(Math.max(0, now - began) * speed);
                if ((now - began) * speed < longest) frame = requestAnimationFrame(step);
            });
        }, { threshold: [0, 0.55] }).observe(card);
    }

    /* ── navbar ── the highlight follows the pointer from link to link ── */
    function glide() {
        var nav = document.querySelector(".navbar nav");
        if (!nav) return;
        var spot = nav.querySelector(".glide");
        nav.querySelectorAll("a").forEach(function (a) {
            a.addEventListener("pointerenter", function () {
                if (spot.style.opacity !== "1") spot.style.transitionDuration = "0ms, 0ms, 200ms";
                spot.style.translate = a.offsetLeft + "px 0";
                spot.style.width = a.offsetWidth + "px";
                spot.offsetWidth; // place it before it fades in
                spot.style.transitionDuration = "";
                spot.style.opacity = "1";
            });
        });
        nav.addEventListener("pointerleave", function () { spot.style.opacity = "0"; });
    }

    /* ── export menu ── opens on hover with a mouse, on click anywhere ── */
    function menu(box) {
        if (!box) return;
        var hovered = false;
        var timer = null;
        var mouse = function (e) { return e.pointerType === "mouse"; };
        box.addEventListener("pointerenter", function (e) {
            if (!mouse(e)) return;
            clearTimeout(timer);
            if (!box.open) hovered = box.open = true;
        });
        box.addEventListener("pointerleave", function (e) {
            if (mouse(e) && hovered) timer = setTimeout(function () { hovered = box.open = false; }, 180);
        });
        // A click on a menu the hover just opened keeps it open instead of closing it.
        box.querySelector("summary").addEventListener("click", function (e) {
            if (hovered) e.preventDefault();
            hovered = false;
        });
        box.addEventListener("keydown", function (e) {
            if (e.key !== "Escape" || !box.open) return;
            hovered = box.open = false;
            box.querySelector("summary").focus();
        });
        box.addEventListener("focusout", function (e) {
            if (e.relatedTarget && !box.contains(e.relatedTarget)) hovered = box.open = false;
        });
    }
    document.addEventListener("pointerdown", function (e) {
        var box = $("export");
        if (box && box.open && !box.contains(e.target)) box.open = false;
    });

    function copier(button, text) {
        var face = button.querySelector("span") || button;
        var old = face.textContent;
        var timer = null;
        button.addEventListener("click", function () {
            navigator.clipboard.writeText(text()).then(
                function () { face.textContent = "Copied"; },
                function () { face.textContent = "Copy failed"; }
            ).then(function () {
                clearTimeout(timer);
                timer = setTimeout(function () { face.textContent = old; }, 1400);
            });
        });
    }

    start();
})();
