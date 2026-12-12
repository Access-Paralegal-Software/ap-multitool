/* Checkout constants for the v1.0.1 price list.
   Seat is 199 USD per seat per year. Firm Pack is 1199 USD.
   Seat and Firm Pack use live Stripe Payment Links.
   Do not store a test checkout URL in this file.
   Author: Alan Woodyard.
*/
(function () {
  var ALLOWED_HOSTS = {
    "buy.stripe.com": true,
    "checkout.stripe.com": true,
    "buy.polar.sh": true,
    "checkout.polar.sh": true,
    "polar.sh": true
  };

  var STATS_WEBSITE_ID = "66a6e7bc-eae4-41df-939f-698d428a7330";
  var STATS_PRIMARY = "/stats/script.js";
  var STATS_FALLBACK = "https://analytics.alanwoodyard.com/script.js";

  function installStatsFallback() {
    if (document.querySelector("script[data-stats-fallback='1']")) {
      return;
    }
    var fallback = document.createElement("script");
    fallback.defer = true;
    fallback.src = STATS_FALLBACK;
    fallback.setAttribute("data-website-id", STATS_WEBSITE_ID);
    fallback.setAttribute("data-stats-fallback", "1");
    document.head.appendChild(fallback);
  }

  function bindStatsScript(script) {
    if (!script || script.getAttribute("data-stats-bound") === "1") {
      return;
    }
    script.setAttribute("data-stats-bound", "1");
    script.addEventListener("error", installStatsFallback);
  }

  function watchStats() {
    var nodes = document.getElementsByTagName("script");
    var index;
    for (index = 0; index < nodes.length; index += 1) {
      if (nodes[index].getAttribute("src") === STATS_PRIMARY) {
        bindStatsScript(nodes[index]);
      }
    }
  }

  window.addEventListener("error", function (event) {
    var target = event.target;
    if (!target || !target.getAttribute) {
      return;
    }
    if (target.getAttribute("src") === STATS_PRIMARY) {
      installStatsFallback();
    }
  }, true);
  watchStats();

  var checkout = {
    author: "Alan Woodyard",
    seat: {
      amountUsd: 199,
      period: "year",
      url: "https://buy.stripe.com/8x2eVfehu4Ql0Mn6PpejK00"
    },
    firmPack: {
      amountUsd: 1199,
      url: "https://buy.stripe.com/dRm6oJa1e3Mh52DddNejK01"
    }
  };

  function confirmedUrl(value) {
    if (typeof value !== "string" || value.indexOf("https://") !== 0) {
      return "";
    }
    var host = "";
    try {
      host = new URL(value).hostname.toLowerCase();
    } catch (err) {
      return "";
    }
    if (!ALLOWED_HOSTS[host]) {
      return "";
    }
    return value;
  }

  function wire(id, url, readyLabel, waitingLabel) {
    var node = document.getElementById(id);
    if (!node) {
      return;
    }
    var live = confirmedUrl(url);
    if (!live) {
      node.removeAttribute("href");
      node.setAttribute("aria-disabled", "true");
      node.textContent = waitingLabel;
      return;
    }
    node.setAttribute("href", live);
    node.removeAttribute("aria-disabled");
    node.textContent = readyLabel;
  }

  function apply() {
    wire(
      "btn-seat-purchase",
      checkout.seat.url,
      "Buy the seat license",
      "Seat checkout is not published"
    );
    wire(
      "btn-firm-pack",
      checkout.firmPack.url,
      "Buy the Firm Pack",
      "Firm Pack checkout is not published"
    );
  }

  window.AP_CHECKOUT = checkout;
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", apply);
  } else {
    apply();
  }
})();
