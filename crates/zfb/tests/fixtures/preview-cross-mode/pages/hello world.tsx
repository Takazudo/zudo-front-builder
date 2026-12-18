// Static page with a filename that needs percent-encoding (#5154): written
// to dist under its decoded name, served at its encoded URL.
export default function DecodedPage() {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>Decoded</title>
      </head>
      <body>
        <h1>CROSS_MODE_DECODED_SPACE_MARKER</h1>
      </body>
    </html>
  );
}
