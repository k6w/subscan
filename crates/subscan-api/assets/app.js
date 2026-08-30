(function () {
    "use strict";

    var tickerBox = document.getElementById("ticker-box");
    var ticker = document.getElementById("ticker");
    if (tickerBox && ticker && window.EventSource) {
        var es = new EventSource("/v1/stream?replay=15");
        es.addEventListener("name", function (e) {
            try {
                var data = JSON.parse(e.data);
                var li = document.createElement("li");
                li.textContent = data.name;
                ticker.insertBefore(li, ticker.firstChild);
                while (ticker.children.length > 15) ticker.removeChild(ticker.lastChild);
                tickerBox.style.display = "block";
            } catch (err) {}
        });
    }

    var input = document.getElementById("apex-input");
    var form = document.getElementById("search-form");
    if (!input || !form) return;

    var timer = null;
    input.addEventListener("input", function () {
        clearTimeout(timer);
        timer = setTimeout(maybeFetch, 300);
    });

    function maybeFetch() {
        var q = input.value.trim();
        if (!q || window.location.pathname !== "/search") return;
        fetch("/v1/search?format=json&apex=" + encodeURIComponent(q))
            .then(function (r) { return r.json(); })
            .then(function (data) {
                var el = document.getElementById("live-hint");
                if (!el) return;
                if (data.total > 0) {
                    el.textContent = data.total + " subdomains found — press Enter for full results";
                    el.style.display = "block";
                } else {
                    el.style.display = "none";
                }
            })
            .catch(function () {});
    }

    var copyBtn = document.getElementById("copy-all");
    if (copyBtn) {
        copyBtn.addEventListener("click", function () {
            var names = Array.prototype.slice
                .call(document.querySelectorAll("ul.names li .hostname"))
                .map(function (name) { return name.textContent.trim(); });
            navigator.clipboard.writeText(names.join("\n")).then(function () {
                var old = copyBtn.textContent;
                copyBtn.textContent = "copied!";
                setTimeout(function () { copyBtn.textContent = old; }, 1200);
            });
        });
    }
})();
