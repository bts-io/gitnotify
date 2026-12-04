// The site is static assets. This script only sends www.gitnotify.app to gitnotify.app, keeping the path and query,
// and hands every other request to the assets unchanged.
export default {
  /** @param {Request} request @param {{ ASSETS: { fetch: (request: Request) => Promise<Response> } }} env */
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.hostname === "www.gitnotify.app") {
      url.hostname = "gitnotify.app";
      return Response.redirect(url.href, 301);
    }
    return env.ASSETS.fetch(request);
  },
};
