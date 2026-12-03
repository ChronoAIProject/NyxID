// These values are embedded in a device build and shown in the QA run summary.
function qaEndpoint(value, name) {
  const url =
    typeof value === "string" && URL.canParse(value) && new URL(value);
  if (
    !url ||
    !/^https:\/\/[^/?#@\\\s]+(?:\/[^?#\\\s]*)?$/i.test(value) ||
    /^(?:127\.|0\.0\.0\.0$|\[::(?:1)?\]$)|(?:^|\.)(?:invalid|localhost)\.?$/i.test(
      url.hostname,
    )
  ) {
    throw new Error(
      `${name} must be a device-accessible HTTPS URL without credentials, a query or a fragment.`,
    );
  }
  return url;
}

function qaApiOrigin(value) {
  return qaEndpoint(value, "QA_API_URL").origin;
}

function validateQaEndpoints(env) {
  qaApiOrigin(env.QA_API_URL);
  if (qaEndpoint(env.QA_FRONTEND_URL, "QA_FRONTEND_URL").pathname !== "/") {
    throw new Error("QA_FRONTEND_URL must be the frontend origin.");
  }
}

if (require.main === module) {
  try {
    validateQaEndpoints(process.env);
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}

module.exports = { qaApiOrigin, validateQaEndpoints };
