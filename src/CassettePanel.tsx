import {
  formatRecordedDatetime,
  useRecordedDatetime,
} from "./cassetteMetadata";

export { formatRecordedDatetime };

function CassettePanel() {
  const datetime = useRecordedDatetime();

  return (
    <section className="cassette-panel" aria-label="Cassette">
      <header className="cassette-header">
        <span className="cassette-title">CASSETTE</span>
      </header>
      <div className="cassette-rows">
        <div className="cassette-row">
          <span className="cassette-label">Recorded</span>
          <span
            className={
              datetime
                ? "cassette-value cassette-value-mono"
                : "cassette-value cassette-value-mono cassette-value-unavailable"
            }
          >
            {datetime ? formatRecordedDatetime(datetime) : "Unavailable"}
          </span>
        </div>
        <div className="cassette-row">
          <span className="cassette-label">Standard</span>
          <span className="cassette-value cassette-value-unavailable">
            Unavailable
          </span>
        </div>
        <div className="cassette-row">
          <span className="cassette-label">Mode</span>
          <span className="cassette-value cassette-value-unavailable">
            Unavailable
          </span>
        </div>
        <div className="cassette-row cassette-row-last">
          <span className="cassette-label">Tape length</span>
          <span className="cassette-value cassette-value-unavailable">
            Unavailable
          </span>
        </div>
      </div>
      <p className="cassette-note">
        Recording date &amp; time are read from the stream and embedded into
        the MP4.
      </p>
    </section>
  );
}

export default CassettePanel;
