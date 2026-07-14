const DISTRIBUTION_FIELD_LAYOUTS = {
  Fixed: [{ field: 'mean', label: 'Value' }],
  Normal: [
    { field: 'mean', label: 'Mean' },
    { field: 'stddev', label: 'Std Dev' },
  ],
  Exponential: [
    { field: 'min', label: 'Min' },
    { field: 'max', label: 'Max' },
    { field: 'exponent', label: 'Exponent' },
  ],
  Uniform: [
    { field: 'min', label: 'Min' },
    { field: 'max', label: 'Max' },
  ],
};

function renderParamGroup(label, inner) {
  return `<div class="param-group"><label class="param-lbl">${label}</label>${inner}</div>`;
}

export function renderDistributionFields({
  dist,
  values,
  fieldNames = {},
  labelOverrides = {},
  inputFactory,
}) {
  const layout = DISTRIBUTION_FIELD_LAYOUTS[dist] || [];
  return layout
    .map(({ field, label, width }) =>
      renderParamGroup(
        labelOverrides[field] ?? label,
        inputFactory(fieldNames[field] ?? field, values[field], width)
      )
    )
    .join('');
}

function formatValue(value, { prefix = '', suffix = '' }) {
  return `${prefix}${value}${suffix}`;
}

export function formatDistributionSummary(dist, values, options = {}) {
  const {
    prefix = '',
    suffix = '',
    rangeSeparator = '–',
  } = options;

  switch (dist) {
    case 'Fixed':
      return `Fixed: ${formatValue(values.mean, { prefix, suffix })}`;
    case 'Normal':
      return `Normal: mean=${formatValue(values.mean, { prefix, suffix })}, stddev=${formatValue(values.stddev, { prefix, suffix })}`;
    case 'Exponential':
      return `Exponential: min=${formatValue(values.min, { prefix, suffix })}, max=${formatValue(values.max, { prefix, suffix })}, exponent=${values.exponent ?? 2}`;
    case 'Uniform':
      return `Uniform: ${formatValue(values.min, { prefix, suffix })}${rangeSeparator}${formatValue(values.max, { prefix, suffix })}`;
    default:
      return dist;
  }
}
