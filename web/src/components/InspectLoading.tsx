export function InspectLoading() {
  return (
    <div className="inspect-loading" aria-live="polite" role="status">
      <span className="inspect-spinner" aria-hidden="true" />
      <span>Đang kiểm tra các tùy chọn chất lượng...</span>
    </div>
  );
}
