import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  output: "export",
  images: { unoptimized: true },
};

// In production the HTTPRoute sends these paths to the server. The static export can't rewrite,
// so only `next dev` proxies them.
if (process.env.NODE_ENV === "development") {
  const configured = process.env.FERRET_SERVER_URL?.trim();
  if (!configured) {
    throw new Error("Set FERRET_SERVER_URL to the server `next dev` proxies to; the dev stack sets it.");
  }
  const serverUrl = configured.replace(/\/$/, "");
  nextConfig.rewrites = async () => [
    { source: "/graphql", destination: `${serverUrl}/graphql` },
    { source: "/mcp", destination: `${serverUrl}/mcp` },
    { source: "/api/:path*", destination: `${serverUrl}/api/:path*` },
    { source: "/auth/:path*", destination: `${serverUrl}/auth/:path*` },
  ];
}

export default nextConfig;
