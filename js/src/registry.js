export function registry(bm25, fields) {
  return {
    'bm25-v1': Object.assign(bm25, {ranking:'bm25-v1', indexes: spec => [spec.index]}),
    'fields-v1': Object.assign(fields, {ranking:'best-field-v1', compactRanking:'bm25f-v1', indexes({fields}) {
      if (!Array.isArray(fields) || !fields.length || fields.length > 8 ||
          new Set(fields.map(f => f?.name)).size !== fields.length ||
          fields.some(f => typeof f?.name !== 'string' || !/^[a-z][a-z0-9-]{0,63}$/.test(f.name) ||
            !Number.isFinite(f.weight) || f.weight <= 0 || f.weight > 100)) {
        throw new Error('Invalid field specification');
      }
      return fields.map(f => f.index);
    }}),
  };
}
